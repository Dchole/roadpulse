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

/// Section speeds below this could be someone on foot, so they are held back until the
/// stretch around them has been checked for walking.
const WALK_CHECK_KMH: f32 = 10.0;
/// How much trip before and after a slow section is looked at to decide it was walking.
const WALK_CONTEXT_MS: i64 = 60_000;
/// Motion history kept for those checks.
const MOTION_KEEP_MS: i64 = 6 * 60_000;

/// Off-road stretches count toward discovering a road only if the vehicle held this speed
/// (20 km/h) for SUSTAIN_S somewhere along them: people on foot never do, vehicles on even a
/// bad track do. Short links between two roads may count the driving just before them.
const DISCOVERY_MIN_MS: f64 = 20.0 / 3.6;
const SUSTAIN_S: f64 = 10.0;
const CONNECTOR_LEAD_S: f64 = 20.0;
/// Window for the trip's top sustained speed (used to check the vehicle type).
const PEAK_SPAN_S: f64 = 30.0;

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

/// A slow section observation waiting for the walking check.
#[derive(Debug, Clone)]
struct HeldObs {
    obs: Obs,
    t_end: i64,
}

/// One step of movement between two fixes, kept for a few minutes.
#[derive(Debug, Clone, Copy)]
struct MotionPt {
    t_ms: i64,
    speed: f64,
    steps: Option<bool>,
}

/// Is a given speed held over a time span? Tracks the shortest run of recent steps lasting
/// at least `span_s` and its average speed.
#[derive(Debug, Clone)]
struct Sustained {
    span_s: f64,
    win: VecDeque<(f64, f64)>, // (dt, distance)
    dt: f64,
    d: f64,
    /// highest average speed over any `span_s`, m/s
    best: f64,
}

impl Sustained {
    fn new(span_s: f64) -> Self {
        Self { span_s, win: VecDeque::new(), dt: 0.0, d: 0.0, best: 0.0 }
    }
    fn push(&mut self, dt: f64, d: f64) {
        self.win.push_back((dt, d));
        self.dt += dt;
        self.d += d;
        while let Some(&(fdt, fd)) = self.win.front() {
            if self.dt - fdt < self.span_s {
                break;
            }
            self.win.pop_front();
            self.dt -= fdt;
            self.d -= fd;
        }
        if self.dt >= self.span_s - 1e-6 {
            self.best = self.best.max(self.d / self.dt);
        }
    }
}

/// What the phone measured about cornering (see VehicleCheck in telemetry.proto).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LeanEvidence {
    pub turns: u32,
    pub ratio_pct: u32,
    pub driver_confirmed: bool,
}

/// Does the trip's vehicle choice fit how it moved?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Fits,
    /// Keep the trip for overall road speeds, but out of per-vehicle figures.
    Mismatch(&'static str),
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
    t_end: i64,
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
    /// The phone's reputation when the trip started.
    pub standing: crate::reputation::Standing,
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
    /// Has the off-road stretch held vehicle speed (inside it / counting the lead-in)?
    offroad_held: Sustained,
    offroad_held_lead: Sustained,
    /// Last few seconds of on-road driving, the lead-in for short links.
    lead: VecDeque<(i64, f64, f64)>,
    dwell_s: f64,
    motion: VecDeque<MotionPt>,
    held_obs: Vec<HeldObs>,
    peak: Sustained,
    /// Evidence about the vehicle type, gathered during the trip.
    pub lean: Option<LeanEvidence>,
    /// Sections where cars were crawling (by other trips' live speeds), and how many of those
    /// this trip went through much faster, as motorbikes filtering through traffic do.
    pub congested: u32,
    pub filtering: u32,
    /// Time span of the observations written for this trip.
    pub obs_span: Option<(i64, i64)>,
    /// Observations dropped as walking.
    pub walking_dropped: u32,
}

impl TripState {
    pub fn new(device_key: i64, trip_key: i64, now_ms: i64) -> Self {
        Self {
            device_key,
            standing: Default::default(),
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
            offroad_held: Sustained::new(SUSTAIN_S),
            offroad_held_lead: Sustained::new(SUSTAIN_S),
            lead: VecDeque::new(),
            dwell_s: 0.0,
            motion: VecDeque::new(),
            held_obs: Vec::new(),
            peak: Sustained::new(PEAK_SPAN_S),
            lean: None,
            congested: 0,
            filtering: 0,
            obs_span: None,
            walking_dropped: 0,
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
        let moved_m = if a.speed.is_some() && b.speed.is_some() { speed * dt } else { dist };
        self.peak.push(dt, moved_m);
        self.motion.push_back(MotionPt { t_ms: b.t_ms, speed, steps: b.steps });
        while self.motion.front().is_some_and(|m| m.t_ms < b.t_ms - MOTION_KEEP_MS) {
            self.motion.pop_front();
        }
        self.release_held(b.t_ms, out);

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
                self.offroad_held = Sustained::new(SUSTAIN_S);
                self.offroad_held_lead = Sustained::new(SUSTAIN_S);
                for &(_, ldt, ld) in &self.lead {
                    self.offroad_held_lead.push(ldt, ld);
                }
            }
            if !parked {
                self.offroad_held.push(dt, moved_m);
                self.offroad_held_lead.push(dt, moved_m);
            }
            // Standing still (junction, pickup) makes GPS jitter that would add fake length.
            let moved = self.offroad.last().is_none_or(|p| haversine(p.lat, p.lon, b.lat, b.lon) >= MIN_STEP_M);
            if !parked && moved {
                self.offroad.push(OffPt { lon: b.lon, lat: b.lat, t_ms: b.t_ms, rough: b.roughness });
            }
            return;
        }
        self.close_offroad(Some((OffPt { lon: mb.lon, lat: mb.lat, t_ms: b.t_ms, rough: b.roughness }, mb.way_id)), out);
        self.lead.push_back((b.t_ms, dt, moved_m));
        while self.lead.front().is_some_and(|l| (b.t_ms - l.0) as f64 / 1000.0 > CONNECTOR_LEAD_S) {
            self.lead.pop_front();
        }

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
            t_end: a.t_ms,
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
        acc.t_end = b.t_ms;
        acc.dist_m += moved_m;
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
        let obs = Obs {
            t_ms: acc.t_start,
            section_id: acc.section_id,
            speed_kmh: ((acc.dist_m / acc.time_s) * 3.6).min(160.0) as f32,
            roughness: (acc.rough_n > 0).then(|| (acc.rough_sum / acc.rough_n as f64) as f32),
            stopped_s: acc.stopped_s as f32,
        };
        // Slow, or footsteps heard while on it (e.g. where the passenger got out): check first.
        let footsteps = self.motion.iter().any(|m| m.t_ms >= acc.t_start && m.t_ms <= acc.t_end && m.steps == Some(true));
        if obs.speed_kmh < WALK_CHECK_KMH || footsteps {
            self.held_obs.push(HeldObs { obs, t_end: acc.t_end });
        } else {
            self.emit(obs, out);
        }
    }

    fn emit(&mut self, obs: Obs, out: &mut Outputs) {
        self.obs_span = Some(match self.obs_span {
            Some((a, b)) => (a.min(obs.t_ms), b.max(obs.t_ms)),
            None => (obs.t_ms, obs.t_ms),
        });
        out.obs.push(obs);
    }

    /// Slow observations whose surrounding minute has been seen: drop them if it was walking.
    fn release_held(&mut self, now_ms: i64, out: &mut Outputs) {
        if self.held_obs.is_empty() {
            return;
        }
        let (ready, wait): (Vec<HeldObs>, Vec<HeldObs>) =
            std::mem::take(&mut self.held_obs).into_iter().partition(|h| now_ms >= h.t_end + WALK_CONTEXT_MS);
        self.held_obs = wait;
        for h in ready {
            // The section plus the minute before it, or plus the minute after: walking starts or
            // ends somewhere, and the driving on the other side shouldn't hide it.
            let (a, b) = (h.obs.t_ms, h.t_end);
            if looks_like_walking(&self.motion, a - WALK_CONTEXT_MS, b) || looks_like_walking(&self.motion, a, b + WALK_CONTEXT_MS) {
                self.walking_dropped += 1;
            } else {
                self.emit(h.obs, out);
            }
        }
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
        // Must be a real stretch of driving, not walking around a compound: long enough, and
        // at vehicle speed for a while (short links may count the driving just before them).
        let is_connector = connector && length_m < MIN_FRAGMENT_M;
        let min_len = if connector { MIN_CONNECTOR_M } else { MIN_FRAGMENT_M };
        let held = if is_connector { &self.offroad_held_lead } else { &self.offroad_held };
        if length_m < min_len || avg_ms < 2.0 || held.best < DISCOVERY_MIN_MS {
            return;
        }
        let r: Vec<f32> = pts.iter().filter_map(|p| p.rough).collect();
        out.fragments.push(Fragment {
            t_ms: pts[0].t_ms,
            coords,
            length_m,
            avg_kmh: (avg_ms * 3.6) as f32,
            roughness: (!r.is_empty()).then(|| r.iter().sum::<f32>() / r.len() as f32),
            connector: is_connector,
        });
    }

    /// Trip ended or went quiet: emit whatever is still open. Held fixes are discarded.
    pub fn finish(&mut self) -> Outputs {
        let mut out = Outputs::default();
        self.close_section(&mut out);
        self.close_offroad(None, &mut out);
        self.release_held(i64::MAX, &mut out);
        self.held.clear();
        out
    }

    /// Highest speed held for 30 s during the trip, km/h.
    pub fn peak_kmh(&self) -> f64 {
        self.peak.best * 3.6
    }

    /// Does the vehicle the driver chose fit how the trip moved?
    pub fn verdict(&self) -> Verdict {
        vehicle_verdict(self.vehicle, self.lean, self.congested, self.filtering, self.peak_kmh())
    }
}

/// Was the person on foot between `from` and `to` (trip time, ms)?
///
/// When the phone reported its footstep check, that decides: on foot if it found a walking
/// rhythm for at least half of the time. Otherwise the movement itself must look like walking:
/// at least 90 s, never faster than 9 km/h, hardly ever stopped, and a steady pace (vehicles
/// crawling in traffic keep stopping and starting).
fn looks_like_walking(motion: &VecDeque<MotionPt>, from: i64, to: i64) -> bool {
    let pts: Vec<&MotionPt> = motion.iter().filter(|m| m.t_ms >= from && m.t_ms <= to).collect();
    if pts.len() < 3 {
        return false;
    }
    let checked: Vec<bool> = pts.iter().filter_map(|m| m.steps).collect();
    if checked.len() >= 3 && checked.len() * 2 >= pts.len() {
        return checked.iter().filter(|s| **s).count() * 2 >= checked.len();
    }
    let span_s = (pts[pts.len() - 1].t_ms - pts[0].t_ms) as f64 / 1000.0;
    if span_s < 90.0 {
        return false;
    }
    let speeds: Vec<f64> = pts.iter().map(|m| m.speed).collect();
    let n = speeds.len() as f64;
    let max = speeds.iter().cloned().fold(0.0, f64::max);
    let stopped = speeds.iter().filter(|s| **s < STOPPED_MS).count() as f64 / n;
    let mean = speeds.iter().sum::<f64>() / n;
    let sd = (speeds.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / n).sqrt();
    max <= 2.5 && stopped <= 0.05 && (0.9..=2.2).contains(&mean) && sd / mean <= 0.25
}

/// Vehicle codes (telemetry.proto).
const MOTORBIKE: i16 = 2;
const TRICYCLE: i16 = 3;

/// Decide whether a trip moved like the vehicle it says. Evidence:
/// - cornering, from the phone: cars, tricycles and trucks feel turns sideways (ratio ~100),
///   motorbikes lean and don't (~0). Ignored when the driver confirmed the vehicle.
/// - filtering: going much faster than the cars around it in crawling traffic.
/// - top speed: tricycles don't hold 70 km/h.
pub fn vehicle_verdict(vehicle: i16, lean: Option<LeanEvidence>, congested: u32, filtering: u32, peak_kmh: f64) -> Verdict {
    if vehicle == 0 {
        return Verdict::Fits;
    }
    let lean = lean.filter(|l| l.turns >= 6 && !l.driver_confirmed);
    let lean_moto = lean.is_some_and(|l| l.ratio_pct < 35);
    let lean_car = lean.is_some_and(|l| l.ratio_pct > 65);
    let jam_moto = congested >= 4 && filtering as f64 >= 0.6 * congested as f64;
    if vehicle == TRICYCLE && peak_kmh > 70.0 {
        return Verdict::Mismatch("too fast for a tricycle");
    }
    if vehicle == MOTORBIKE {
        // Stuck in traffic alone doesn't prove much (bikes can't always get through), so the
        // cornering has to say "car" too.
        if lean_car && !jam_moto {
            return Verdict::Mismatch("moved like a car, not a motorbike");
        }
    } else if lean_moto || jam_moto && !lean_car {
        return Verdict::Mismatch("moved like a motorbike");
    }
    Verdict::Fits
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
                steps: None,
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

    /// Fixes every `step_s` along the road at `kmh`, with the footstep flag set as given.
    fn walk(lon0: f64, kmh: f64, n: usize, t0: i64, step_s: i64, steps: Option<bool>) -> Vec<AbsFix> {
        let ms = kmh / 3.6;
        let deg_per_m = 1.0 / (111_320.0 * 4.9f64.to_radians().cos());
        (0..n)
            .map(|i| AbsFix {
                t_ms: t0 + i as i64 * step_s * 1000,
                lat: 4.900,
                lon: lon0 + ms * step_s as f64 * i as f64 * deg_per_m,
                speed: Some(ms as f32),
                heading: 90,
                accuracy: 5.0,
                roughness: None,
                steps,
            })
            .collect()
    }

    fn run(fixes: &[AbsFix]) -> (TripState, Outputs) {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let mut out = t.process(fixes, &on_road(fixes), false, &idx);
        let fin = t.finish();
        out.obs.extend(fin.obs);
        out.fragments.extend(fin.fragments);
        (t, out)
    }

    #[test]
    fn walking_after_the_ride_is_dropped_when_the_phone_hears_footsteps() {
        // Drive 1 km at 36 km/h, then walk 500 m along the same road with footsteps detected.
        let mut fixes = drive(-1.769, 36.0, 50, 0);
        let last = *fixes.last().unwrap();
        fixes.extend(walk(last.lon, 5.0, 180, last.t_ms + 2000, 2, Some(true)));
        let (t, out) = run(&fixes);
        assert!(out.obs.iter().all(|o| o.speed_kmh > 20.0), "walking leaked: {:?}", out.obs);
        assert!(t.walking_dropped >= 3, "{}", t.walking_dropped);
    }

    #[test]
    fn walking_is_dropped_without_footstep_data_too() {
        let mut fixes = drive(-1.769, 36.0, 50, 0);
        let last = *fixes.last().unwrap();
        fixes.extend(walk(last.lon, 5.0, 180, last.t_ms + 2000, 2, None));
        let (t, out) = run(&fixes);
        // Every walking-pace reading is gone. Without footsteps, the one section where the
        // driving turned into walking (half of each, ~19 km/h) can't be told apart; with the
        // phone's footstep check it is dropped too (test above).
        assert!(out.obs.iter().all(|o| o.speed_kmh > 15.0), "walking leaked: {:?}", out.obs);
        assert!(t.walking_dropped >= 3, "{}", t.walking_dropped);
    }

    #[test]
    fn stop_and_go_traffic_is_kept() {
        // 6 minutes of jam: 20 s creeping at 8 km/h, 10 s stopped, repeated. No footsteps.
        let deg_per_m = 1.0 / (111_320.0 * 4.9f64.to_radians().cos());
        let mut fixes = Vec::new();
        let (mut lon, mut t) = (-1.769, 0i64);
        for k in 0..180 {
            let moving = k % 15 < 10;
            let v = if moving { 8.0 / 3.6 } else { 0.0 };
            lon += v * 2.0 * deg_per_m;
            t += 2000;
            fixes.push(AbsFix { t_ms: t, lat: 4.9, lon, speed: Some(v as f32), heading: 90, accuracy: 5.0, roughness: None, steps: Some(false) });
        }
        let (t, out) = run(&fixes);
        assert!(out.obs.len() >= 4, "jam readings were dropped: {:?}", out.obs);
        assert_eq!(t.walking_dropped, 0);
    }

    #[test]
    fn steady_creep_in_traffic_with_no_footsteps_is_kept() {
        // The phone checked and heard no footsteps, so steady slow movement is a vehicle.
        let fixes = walk(-1.769, 5.0, 200, 0, 2, Some(false));
        let (t, out) = run(&fixes);
        assert!(!out.obs.is_empty());
        assert_eq!(t.walking_dropped, 0);
    }

    fn offroad_run(kmh: f64, n: usize, steps: Option<bool>) -> Outputs {
        let (idx, _) = road();
        let mut t = TripState::new(1, 2, 0);
        let on = drive(-1.769, 30.0, 10, 0);
        let last = *on.last().unwrap();
        let v = kmh / 3.6;
        let off: Vec<AbsFix> = (1..=n as i64)
            .map(|i| AbsFix { t_ms: last.t_ms + i * 2000, lat: last.lat + i as f64 * v * 2.0 / 111_320.0, speed: Some(v as f32), steps, ..last })
            .collect();
        let mut fixes = on.clone();
        fixes.extend(off.iter().copied());
        let mut m = on_road(&on);
        m.extend(off.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: None }));
        let mut out = t.process(&fixes, &m, false, &idx);
        out.fragments.extend(t.finish().fragments);
        out
    }

    #[test]
    fn footpaths_walked_are_not_discovered_roads() {
        // 400 m off-road at walking pace (and at jogging pace): not a road.
        assert!(offroad_run(5.0, 150, None).fragments.is_empty());
        assert!(offroad_run(12.0, 60, None).fragments.is_empty());
        // A rough track driven at 22 km/h is.
        assert_eq!(offroad_run(22.0, 35, None).fragments.len(), 1);
    }

    #[test]
    fn sustained_speed_needs_the_whole_span() {
        let mut s = Sustained::new(10.0);
        for _ in 0..4 {
            s.push(2.0, 2.0 * 8.0); // 8 s at 8 m/s: not long enough yet
        }
        assert_eq!(s.best, 0.0);
        s.push(2.0, 2.0 * 8.0);
        assert!((s.best - 8.0).abs() < 1e-9);
        for _ in 0..20 {
            s.push(2.0, 2.0); // slows to 1 m/s; best stays
        }
        assert!((s.best - 8.0).abs() < 1e-9);
    }

    fn lean(turns: u32, ratio_pct: u32) -> Option<LeanEvidence> {
        Some(LeanEvidence { turns, ratio_pct, driver_confirmed: false })
    }

    #[test]
    fn vehicle_verdicts() {
        use Verdict::*;
        // A "car" that leans into corners is a motorbike.
        assert_eq!(vehicle_verdict(1, lean(10, 15), 0, 0, 60.0), Mismatch("moved like a motorbike"));
        // ... unless the driver confirmed the car when asked.
        assert_eq!(vehicle_verdict(1, Some(LeanEvidence { turns: 10, ratio_pct: 15, driver_confirmed: true }), 0, 0, 60.0), Fits);
        // Too few corners to say.
        assert_eq!(vehicle_verdict(1, lean(3, 10), 0, 0, 60.0), Fits);
        // A "car" that keeps filtering through jams, with no cornering data.
        assert_eq!(vehicle_verdict(1, None, 6, 5, 50.0), Mismatch("moved like a motorbike"));
        // ...but cornering like a car outweighs that (e.g. a car taking a bus lane).
        assert_eq!(vehicle_verdict(1, lean(10, 95), 6, 5, 50.0), Fits);
        // A car in jams like everyone else.
        assert_eq!(vehicle_verdict(1, lean(10, 90), 8, 0, 50.0), Fits);
        // A "motorbike" that corners like a car.
        assert_eq!(vehicle_verdict(2, lean(12, 92), 0, 0, 60.0), Mismatch("moved like a car, not a motorbike"));
        assert_eq!(vehicle_verdict(2, lean(12, 10), 5, 4, 60.0), Fits);
        // A "tricycle" holding 90 km/h.
        assert_eq!(vehicle_verdict(3, None, 0, 0, 90.0), Mismatch("too fast for a tricycle"));
        assert_eq!(vehicle_verdict(3, lean(10, 95), 0, 0, 45.0), Fits);
        // Unknown vehicle: nothing to check.
        assert_eq!(vehicle_verdict(0, lean(10, 10), 9, 9, 120.0), Fits);
    }

    #[test]
    fn peak_speed_is_tracked() {
        let (t, _) = run(&drive(-1.769, 72.0, 40, 0));
        assert!((t.peak_kmh() - 72.0).abs() < 1.0, "{}", t.peak_kmh());
    }
}
