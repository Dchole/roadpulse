//! Per-trip processing: privacy trimming, turning matched GPS fixes into
//! per-section speed observations, and collecting off-road driving.
//!
//! This module is pure logic (no I/O) so it can be unit tested.

use crate::index::SectionIndex;
use crate::matcher::Matched;
use rp_common::geo::haversine;
use rp_proto::AbsFix;
use std::collections::VecDeque;

/// Fixes this close to where a trip starts or ends are never used,
/// so nobody can learn where a driver lives or stops.
pub const PRIVACY_RADIUS_M: f64 = 300.0;
/// A gap longer than this splits the trip (tunnel, phone asleep, lost signal).
const MAX_GAP_S: f64 = 60.0;
/// Faster than this between two fixes is a GPS glitch (162 km/h).
const MAX_SPEED_MS: f64 = 45.0;
/// Below this the vehicle counts as stopped (3 km/h).
const STOPPED_MS: f64 = 0.8;
/// Stopped longer than this = parked / waiting for a passenger, not traffic.
const DWELL_LIMIT_S: f64 = 90.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Obs {
    pub t_ms: i64,
    pub section_id: i64,
    pub speed_kmh: f32,
    pub roughness: Option<f32>,
    pub stopped_s: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fragment {
    pub t_ms: i64,
    pub coords: Vec<(f64, f64)>,
    pub length_m: f64,
    pub avg_kmh: f32,
    pub roughness: Option<f32>,
    /// Short stretch that leaves one known road and joins a different one. Kept only if the
    /// road network's own way between its ends is much longer (checked against the router).
    pub connector: bool,
}

#[derive(Debug, Default)]
pub struct Outputs {
    /// vehicle type of the trip (proto Vehicle enum)
    pub vehicle: i16,
    pub obs: Vec<Obs>,
    pub fragments: Vec<Fragment>,
    pub metres: f64,
}

#[derive(Debug, Clone)]
struct SectionAcc {
    section_id: i64,
    section_len: f64,
    t_start: i64,
    time_s: f64,
    dist_m: f64,
    stopped_s: f64,
    rough_sum: f64,
    rough_n: u32,
    /// stopped time added during the current stop, removed again if the stop turns out to be parking
    dwell_added: f64,
}

/// Off-road stretches shorter than this are usually GPS drift...
const MIN_FRAGMENT_M: f64 = 150.0;
/// ...unless they join two different known roads (a short missing link between streets).
const MIN_CONNECTOR_M: f64 = 30.0;
/// Off-road points closer than this to the previous one are jitter, not movement.
const MIN_STEP_M: f64 = 5.0;

#[derive(Debug, Clone, Copy)]
struct OffPt {
    lon: f64,
    lat: f64,
    t_ms: i64,
    rough: Option<f32>,
}

#[derive(Debug)]
pub struct TripState {
    pub device_key: i64,
    pub vehicle: i16,
    pub trip_key: i64,
    /// wall-clock ms of the last batch, for expiry
    pub last_batch_ms: i64,
    first: Option<(f64, f64)>,
    started: bool,
    held: VecDeque<AbsFix>,
    last: Option<(AbsFix, Matched)>,
    open: Option<SectionAcc>,
    offroad: Vec<OffPt>,
    /// Known road the current off-road stretch left from.
    offroad_from: Option<i64>,
    dwell_s: f64,
}

impl TripState {
    pub fn new(device_key: i64, trip_key: i64, now_ms: i64) -> Self {
        Self {
            device_key,
            vehicle: 0,
            trip_key,
            last_batch_ms: now_ms,
            first: None,
            started: false,
            held: VecDeque::new(),
            last: None,
            open: None,
            offroad: Vec::new(),
            offroad_from: None,
            dwell_s: 0.0,
        }
    }

    /// Accept new fixes and return the ones that are safe to process now.
    /// Drops the start of the trip and holds back the most recent stretch until
    /// the driver has moved on; on trip end the held stretch is discarded.
    /// `trimmed_on_device`: the app already did this, so everything valid is passed on.
    pub fn admit(&mut self, mut fixes: Vec<AbsFix>, trip_end: bool, trimmed_on_device: bool) -> Vec<AbsFix> {
        fixes.sort_by_key(|f| f.t_ms);
        let mut newest = self.held.back().map(|f| f.t_ms).or(self.last.map(|l| l.0.t_ms)).unwrap_or(i64::MIN);
        for f in fixes {
            if f.t_ms <= newest || !rp_common::in_ghana(f.lat, f.lon) || f.accuracy > 50.0 {
                continue;
            }
            newest = f.t_ms;
            let first = *self.first.get_or_insert((f.lat, f.lon));
            if !self.started && !trimmed_on_device {
                if haversine(first.0, first.1, f.lat, f.lon) < PRIVACY_RADIUS_M {
                    continue;
                }
                self.started = true;
            }
            self.held.push_back(f);
        }
        if trimmed_on_device {
            self.started = true;
            return self.held.drain(..).collect();
        }
        if trip_end {
            self.held.clear();
            return Vec::new();
        }
        let mut out = Vec::new();
        while self.held.len() >= 2 && path_len(self.held.iter().skip(1)) >= PRIVACY_RADIUS_M {
            out.push(self.held.pop_front().unwrap());
        }
        out
    }

    /// The previous processed fix, prepended to the next window so map matching
    /// and speeds are continuous across batches.
    pub fn context(&self) -> Option<AbsFix> {
        self.last.map(|l| l.0)
    }

    /// Process a window of fixes with their map-matched points.
    /// If `has_context`, window[0] is the context fix from the previous call.
    pub fn process(&mut self, window: &[AbsFix], matched: &[Matched], has_context: bool, index: &SectionIndex) -> Outputs {
        let mut out = Outputs::default();
        debug_assert_eq!(window.len(), matched.len());
        let start = if has_context { 1 } else { 0 };
        for i in start..window.len() {
            let (b, mb) = (window[i], matched[i]);
            let prev = if i == 0 { None } else { Some((window[i - 1], matched[i - 1])) };
            let prev = if has_context && i == 1 { self.last.or(prev) } else { prev };
            if let Some((a, ma)) = prev {
                self.step(a, ma, b, mb, index, &mut out);
            }
            self.last = Some((b, mb));
        }
        out
    }

    fn step(&mut self, a: AbsFix, ma: Matched, b: AbsFix, mb: Matched, index: &SectionIndex, out: &mut Outputs) {
        let dt = (b.t_ms - a.t_ms) as f64 / 1000.0;
        let dist = haversine(ma.lat, ma.lon, mb.lat, mb.lon);
        if dt <= 0.0 || dt > MAX_GAP_S || dist / dt > MAX_SPEED_MS {
            self.close_section(out);
            self.close_offroad(None, out);
            self.dwell_s = 0.0;
            return;
        }
        // Doppler speed from the GPS chip is more accurate than position differences.
        let speed = match (a.speed, b.speed) {
            (Some(x), Some(y)) => (x as f64 + y as f64) / 2.0,
            _ => dist / dt,
        };
        out.metres += dist;

        if speed < STOPPED_MS {
            self.dwell_s += dt;
        } else {
            self.dwell_s = 0.0;
        }
        let parked = self.dwell_s > DWELL_LIMIT_S;

        // Off-road driving.
        if mb.way_id.is_none() {
            self.close_section(out);
            if self.offroad.is_empty() {
                // Anchor the fragment where it left the known road.
                self.offroad.push(OffPt { lon: ma.lon, lat: ma.lat, t_ms: a.t_ms, rough: a.roughness });
                self.offroad_from = ma.way_id;
            }
            // Standing still (junction, pickup) makes GPS jitter that would add fake length.
            let moved = self.offroad.last().is_none_or(|p| haversine(p.lat, p.lon, b.lat, b.lon) >= MIN_STEP_M);
            if !parked && moved {
                self.offroad.push(OffPt { lon: b.lon, lat: b.lat, t_ms: b.t_ms, rough: b.roughness });
            }
            return;
        }
        self.close_offroad(Some((OffPt { lon: mb.lon, lat: mb.lat, t_ms: b.t_ms, rough: b.roughness }, mb.way_id)), out);

        let Some(section) = mb.way_id.and_then(|w| index.lookup(w, mb.lon, mb.lat)) else {
            self.close_section(out);
            return;
        };
        if self.open.as_ref().is_some_and(|o| o.section_id != section.id) {
            self.close_section(out);
        }
        let acc = self.open.get_or_insert_with(|| SectionAcc {
            section_id: section.id,
            section_len: section.length_m,
            t_start: a.t_ms,
            time_s: 0.0,
            dist_m: 0.0,
            stopped_s: 0.0,
            rough_sum: 0.0,
            rough_n: 0,
            dwell_added: 0.0,
        });
        if parked {
            // Waiting for a passenger is not traffic: take back the stop time counted so far.
            acc.time_s -= acc.dwell_added;
            acc.stopped_s -= acc.dwell_added;
            acc.dwell_added = 0.0;
            return;
        }
        if speed < STOPPED_MS {
            acc.dwell_added += dt;
        } else {
            acc.dwell_added = 0.0;
        }
        acc.time_s += dt;
        acc.dist_m += if a.speed.is_some() && b.speed.is_some() { speed * dt } else { dist };
        if speed < STOPPED_MS {
            acc.stopped_s += dt;
        }
        if let Some(r) = b.roughness {
            acc.rough_sum += r as f64;
            acc.rough_n += 1;
        }
    }

    fn close_section(&mut self, out: &mut Outputs) {
        let Some(acc) = self.open.take() else { return };
        let enough_dist = acc.dist_m >= (0.3 * acc.section_len).min(15.0);
        let jammed = acc.time_s >= 30.0 && acc.dist_m >= 5.0;
        if acc.time_s < 2.0 || !(enough_dist || jammed) {
            return;
        }
        out.obs.push(Obs {
            t_ms: acc.t_start,
            section_id: acc.section_id,
            speed_kmh: ((acc.dist_m / acc.time_s) * 3.6).min(160.0) as f32,
            roughness: (acc.rough_n > 0).then(|| (acc.rough_sum / acc.rough_n as f64) as f32),
            stopped_s: acc.stopped_s as f32,
        });
    }

    fn close_offroad(&mut self, rejoin: Option<(OffPt, Option<i64>)>, out: &mut Outputs) {
        if self.offroad.is_empty() {
            return;
        }
        let mut pts = std::mem::take(&mut self.offroad);
        let from = self.offroad_from.take();
        let mut to = None;
        if let Some((p, w)) = rejoin {
            pts.push(p);
            to = w;
        }
        // Left one known road and joined a different one: possibly a short missing link.
        let connector = matches!((from, to), (Some(a), Some(b)) if a != b);
        if pts.len() < if connector { 3 } else { 4 } {
            return;
        }
        let coords: Vec<(f64, f64)> = pts.iter().map(|p| (p.lon, p.lat)).collect();
        let length_m = rp_common::geo::line_length(&coords);
        let secs = (pts[pts.len() - 1].t_ms - pts[0].t_ms) as f64 / 1000.0;
        let avg_ms = if secs > 0.0 { length_m / secs } else { 0.0 };
        // Must be a real stretch of driving, not walking around a compound.
        let min_len = if connector { MIN_CONNECTOR_M } else { MIN_FRAGMENT_M };
        if length_m < min_len || avg_ms < 2.0 {
            return;
        }
        let r: Vec<f32> = pts.iter().filter_map(|p| p.rough).collect();
        out.fragments.push(Fragment {
            t_ms: pts[0].t_ms,
            coords,
            length_m,
            avg_kmh: (avg_ms * 3.6) as f32,
            roughness: (!r.is_empty()).then(|| r.iter().sum::<f32>() / r.len() as f32),
            connector: connector && length_m < MIN_FRAGMENT_M,
        });
    }

    /// Trip ended or went quiet: emit whatever is still open. Held fixes are discarded.
    pub fn finish(&mut self) -> Outputs {
        let mut out = Outputs::default();
        self.close_section(&mut out);
        self.close_offroad(None, &mut out);
        self.held.clear();
        out
    }
}

fn path_len<'a>(it: impl Iterator<Item = &'a AbsFix>) -> f64 {
    let mut prev: Option<&AbsFix> = None;
    let mut sum = 0.0;
    for f in it {
        if let Some(p) = prev {
            sum += haversine(p.lat, p.lon, f.lat, f.lon);
        }
        prev = Some(f);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Section;

    const WAY: i64 = 42;

    /// A straight east-west road near Takoradi, split into 100 m sections.
    fn road() -> (SectionIndex, Vec<(f64, f64)>) {
        let line = vec![(-1.770, 4.900), (-1.750, 4.900)];
        let mut idx = SectionIndex::default();
        for (i, p) in rp_common::geo::split_line(&line, 100.0).into_iter().enumerate() {
            idx.insert(WAY, Section::new(WAY * 1000 + i as i64, p));
        }
        (idx, line)
    }

    /// Fixes every 2 s along the road at `kmh`, starting at lon0.
    fn drive(lon0: f64, kmh: f64, n: usize, t0: i64) -> Vec<AbsFix> {
        let ms = kmh / 3.6;
        let deg_per_m = 1.0 / (111_320.0 * 4.9f64.to_radians().cos());
        (0..n)
            .map(|i| AbsFix {
                t_ms: t0 + i as i64 * 2000,
                lat: 4.900,
                lon: lon0 + ms * 2.0 * i as f64 * deg_per_m,
                speed: Some(ms as f32),
                heading: 90,
                accuracy: 5.0,
                roughness: Some(0.6),
            })
            .collect()
    }

    fn on_road(f: &[AbsFix]) -> Vec<Matched> {
        f.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: Some(WAY) }).collect()
    }

    #[test]
    fn trims_trip_start_and_end() {
        let mut t = TripState::new(1, 2, 0);
        let fixes = drive(-1.770, 36.0, 200, 0); // 10 m/s, 2 km
        let ready = t.admit(fixes.clone(), false, false);
        // Nothing within 300 m of the start, and the last ~300 m held back.
        let first = ready.first().unwrap();
        assert!(haversine(4.9, -1.770, first.lat, first.lon) >= PRIVACY_RADIUS_M);
        let last = ready.last().unwrap();
        let end = fixes.last().unwrap();
        assert!(haversine(last.lat, last.lon, end.lat, end.lon) >= PRIVACY_RADIUS_M - 25.0);
        // Ending the trip discards the held stretch.
        assert!(t.admit(vec![], true, false).is_empty());
    }

    #[test]
    fn trusts_trimming_done_on_the_phone() {
        let mut t = TripState::new(1, 2, 0);
        let fixes = drive(-1.770, 36.0, 50, 0);
        let n = fixes.iter().filter(|f| f.accuracy <= 50.0).count();
        assert_eq!(t.admit(fixes, false, true).len(), n);
        let more = drive(-1.760, 36.0, 5, 60_000);
        // The final batch's fixes are passed on too: the phone already dropped the last 300 m.
        assert_eq!(t.admit(more, true, true).len(), 5);
    }

    #[test]
    fn computes_section_speeds() {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let fixes = drive(-1.769, 36.0, 60, 0);
        let m = on_road(&fixes);
        let mut out = t.process(&fixes, &m, false, &idx);
        out.obs.extend(t.finish().obs);
        assert!(out.obs.len() >= 8, "{:?}", out.obs.len());
        for o in &out.obs {
            assert!((o.speed_kmh - 36.0).abs() < 1.0, "{o:?}");
            assert_eq!(o.roughness, Some(0.6));
        }
        // Each section reported once.
        let mut ids: Vec<_> = out.obs.iter().map(|o| o.section_id).collect();
        ids.dedup();
        assert_eq!(ids.len(), out.obs.len());
    }

    #[test]
    fn long_stop_is_not_traffic() {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let mut fixes = drive(-1.769, 36.0, 10, 0);
        let p = *fixes.last().unwrap();
        // Parked for 5 minutes (passenger pickup), then drive on.
        for i in 1..=150 {
            fixes.push(AbsFix { t_ms: p.t_ms + i * 2000, speed: Some(0.0), ..p });
        }
        let rest = drive(p.lon, 36.0, 20, p.t_ms + 302_000);
        fixes.extend(rest.into_iter().skip(1));
        let m = on_road(&fixes);
        let mut out = t.process(&fixes, &m, false, &idx);
        out.obs.extend(t.finish().obs);
        for o in &out.obs {
            assert!(o.speed_kmh > 10.0, "parking leaked into speeds: {o:?}");
        }
    }

    #[test]
    fn detects_offroad_fragment() {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let on = drive(-1.769, 30.0, 10, 0);
        let last = *on.last().unwrap();
        // Turn north onto an unmapped path for ~400 m at ~20 km/h.
        let off: Vec<AbsFix> = (1..=70)
            .map(|i| AbsFix { t_ms: last.t_ms + i * 1000, lat: last.lat + i as f64 * 5.6 / 111_320.0, ..last })
            .collect();
        let mut fixes = on.clone();
        fixes.extend(off.iter().copied());
        let mut m = on_road(&on);
        m.extend(off.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: None }));
        let mut out = t.process(&fixes, &m, false, &idx);
        out.fragments.extend(t.finish().fragments);
        assert_eq!(out.fragments.len(), 1);
        let f = &out.fragments[0];
        assert!(f.length_m > 350.0 && f.length_m < 450.0, "{}", f.length_m);
        assert!((f.avg_kmh - 20.0).abs() < 3.0, "{}", f.avg_kmh);
    }

    #[test]
    fn short_link_between_two_roads_is_a_connector() {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let on = drive(-1.769, 30.0, 10, 0);
        let last = *on.last().unwrap();
        // 80 m north across an unmapped link at ~20 km/h, then onto a different road.
        let off: Vec<AbsFix> = (1..=14)
            .map(|i| AbsFix { t_ms: last.t_ms + i * 1000, lat: last.lat + i as f64 * 5.6 / 111_320.0, ..last })
            .collect();
        let end = *off.last().unwrap();
        let other: Vec<AbsFix> = (1..=10)
            .map(|i| AbsFix { t_ms: end.t_ms + i * 1000, lat: end.lat + 0.0001, lon: end.lon + i as f64 * 8.0 / 111_320.0, ..end })
            .collect();
        let mut fixes = on.clone();
        fixes.extend(off.iter().copied());
        fixes.extend(other.iter().copied());
        let mut m = on_road(&on);
        m.extend(off.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: None }));
        m.extend(other.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: Some(999) }));
        let out = t.process(&fixes, &m, false, &idx);
        assert_eq!(out.fragments.len(), 1, "short link was dropped");
        assert!(out.fragments[0].connector);

        // The same short excursion returning to the same road is drift, not a link.
        let mut t = TripState::new(1, 3, 0);
        let mut m = on_road(&on);
        m.extend(off.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: None }));
        let back: Vec<AbsFix> = other.iter().map(|f| AbsFix { lat: on[0].lat, ..*f }).collect();
        let mut fixes = on.clone();
        fixes.extend(off.iter().copied());
        fixes.extend(back.iter().copied());
        m.extend(on_road(&back));
        let out = t.process(&fixes, &m, false, &idx);
        assert!(out.fragments.is_empty());
    }

    #[test]
    fn context_carries_across_windows() {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let fixes = drive(-1.769, 36.0, 60, 0);
        let (w1, w2) = fixes.split_at(30);
        let mut obs = t.process(w1, &on_road(w1), false, &idx).obs;
        let mut w = vec![t.context().unwrap()];
        w.extend_from_slice(w2);
        obs.extend(t.process(&w, &on_road(&w), true, &idx).obs);
        obs.extend(t.finish().obs);
        let mut ids: Vec<_> = obs.iter().map(|o| o.section_id).collect();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "a section was split across windows");
    }
}
