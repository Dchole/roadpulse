//! Per-device reputation: phones whose trips agree with what other trips show earn trust;
//! phones whose trips keep disagreeing, or keep being flagged, count for less and are ignored
//! after a while, until they start agreeing again.
//!
//! The score is kept per anonymous device key (a salted one-way hash of the install ID) and is
//! only counts: no places, routes or times of trips. A driver who resets the install ID starts
//! again as a new phone, so new phones start with little trust and earn it.

/// Weight of a phone with no history. Two new phones together (0.8) can't confirm slow live
/// traffic on their own; three can, and so can one phone with a track record plus one new one.
pub const NEW_WEIGHT: f32 = 0.4;
/// Each trip with evidence fades older evidence a little, so behaviour can change.
const DECAY: f32 = 0.95;
/// Ignored below this weight, once there's enough evidence against the phone...
const BLOCK_BELOW: f32 = 0.2;
const BLOCK_MIN_DISAGREE: f32 = 4.0;
/// ...and trusted again from this weight (higher than BLOCK_BELOW, so it doesn't flap).
const UNBLOCK_FROM: f32 = 0.3;
/// A trip needs this many comparisons to count at all, and this many to count fully.
const MIN_COMPARED: f32 = 2.0;
const FULL_COMPARED: f32 = 5.0;

/// What a trip needs to know about its phone while it runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Standing {
    /// How much its live readings count.
    pub weight: f32,
    /// False once the phone is ignored: readings are kept for comparison only.
    pub trusted: bool,
}

impl Default for Standing {
    fn default() -> Self {
        Standing { weight: NEW_WEIGHT, trusted: true }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Trust {
    /// Faded counts of trips that agreed / disagreed with other trips, plus flags.
    pub agree: f32,
    pub disagree: f32,
    pub trips: i32,
    /// Trips that could be compared with anything.
    pub compared: i32,
    /// Trips flagged: vehicle doesn't fit, impossible speeds.
    pub flags: i32,
    pub blocked: bool,
}

/// What one finished trip showed, compared with other trips on the same road sections.
#[derive(Debug, Clone, Copy, Default)]
pub struct TripEvidence {
    /// Sections compared with other trips there within ±10 minutes, and how many agreed.
    pub live_compared: u32,
    pub live_agreed: u32,
    /// Sections with no other trip nearby in time, compared with the usual speed at that hour
    /// instead (weaker: traffic varies from day to day). This lets phones on quiet roads earn
    /// trust too.
    pub usual_compared: u32,
    pub usual_agreed: u32,
    /// The trip didn't move like the vehicle picked, and the driver didn't confirm it.
    pub vehicle_mismatch: bool,
    /// Speeds no road vehicle in Ghana holds (several sections over 160 km/h).
    pub impossible_speed: bool,
}

impl Trust {
    /// How much this phone's readings count, 0..1.
    pub fn weight(&self) -> f32 {
        if self.blocked {
            return 0.0;
        }
        self.raw_weight()
    }

    fn raw_weight(&self) -> f32 {
        // Beta-style mean: a new phone starts at NEW_WEIGHT and moves with evidence.
        (self.agree + 2.0 * NEW_WEIGHT) / (self.agree + self.disagree + 2.0)
    }

    /// Add one finished trip.
    pub fn update(mut self, ev: &TripEvidence) -> Trust {
        self.trips += 1;
        let compared = ev.live_compared as f32 + 0.5 * ev.usual_compared as f32;
        let agreed = ev.live_agreed as f32 + 0.5 * ev.usual_agreed as f32;
        let counts = compared >= MIN_COMPARED;
        let flagged = ev.vehicle_mismatch || ev.impossible_speed;
        if !counts && !flagged {
            return self;
        }
        self.agree *= DECAY;
        self.disagree *= DECAY;
        if counts {
            self.compared += 1;
            let scale = (compared / FULL_COMPARED).min(1.0);
            let frac = agreed / compared;
            if frac >= 0.7 {
                self.agree += scale;
            } else if frac <= 0.4 {
                self.disagree += scale;
            } else {
                self.agree += 0.5 * scale;
                self.disagree += 0.5 * scale;
            }
        }
        if flagged {
            self.flags += 1;
        }
        if ev.vehicle_mismatch {
            self.disagree += 1.0;
        }
        if ev.impossible_speed {
            self.disagree += 2.5;
        }
        let w = self.raw_weight();
        if !self.blocked && w < BLOCK_BELOW && self.disagree >= BLOCK_MIN_DISAGREE {
            self.blocked = true;
        } else if self.blocked && w >= UNBLOCK_FROM {
            self.blocked = false;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> TripEvidence {
        TripEvidence { live_compared: 8, live_agreed: 7, ..Default::default() }
    }
    fn bad() -> TripEvidence {
        TripEvidence { live_compared: 8, live_agreed: 1, ..Default::default() }
    }

    #[test]
    fn new_phones_start_low_and_earn_trust() {
        let mut t = Trust::default();
        assert!((t.weight() - NEW_WEIGHT).abs() < 1e-6);
        for _ in 0..10 {
            t = t.update(&good());
        }
        assert!(t.weight() > 0.8, "{}", t.weight());
        assert_eq!(t.compared, 10);
    }

    #[test]
    fn quiet_roads_earn_trust_more_slowly() {
        let usual = TripEvidence { usual_compared: 8, usual_agreed: 8, ..Default::default() };
        let (mut a, mut b) = (Trust::default(), Trust::default());
        for _ in 0..3 {
            a = a.update(&good());
            b = b.update(&TripEvidence { usual_compared: 4, usual_agreed: 4, ..Default::default() });
        }
        assert!(b.weight() > NEW_WEIGHT && b.weight() < a.weight());
        assert!(Trust::default().update(&usual).weight() > NEW_WEIGHT);
    }

    #[test]
    fn nothing_to_compare_changes_nothing() {
        let t = Trust::default().update(&TripEvidence { live_compared: 1, live_agreed: 0, ..Default::default() });
        assert_eq!(t.weight(), NEW_WEIGHT);
        assert_eq!((t.trips, t.compared), (1, 0));
    }

    #[test]
    fn a_phone_that_keeps_disagreeing_is_ignored_then_recovers() {
        let mut t = Trust::default();
        let mut blocked_after = None;
        for i in 1..=10 {
            t = t.update(&bad());
            if t.blocked && blocked_after.is_none() {
                blocked_after = Some(i);
            }
        }
        assert_eq!(blocked_after, Some(5), "blocked after 5 bad trips");
        assert_eq!(t.weight(), 0.0);
        // Readings from a blocked phone are still compared; agreeing again lifts the block.
        let mut good_trips = 0;
        while t.blocked {
            t = t.update(&good());
            good_trips += 1;
            assert!(good_trips < 10);
        }
        assert!(good_trips >= 3, "takes a few good trips: {good_trips}");
        assert!(t.weight() >= 0.3);
    }

    #[test]
    fn one_bad_trip_among_good_ones_is_forgiven() {
        let mut t = Trust::default();
        for _ in 0..8 {
            t = t.update(&good());
        }
        let before = t.weight();
        t = t.update(&bad());
        assert!(!t.blocked && t.weight() > 0.6 && t.weight() < before);
    }

    #[test]
    fn flags_count_against_the_phone() {
        let mismatch = TripEvidence { vehicle_mismatch: true, ..Default::default() };
        let mut t = Trust::default();
        for _ in 0..3 {
            t = t.update(&mismatch);
        }
        assert!(t.weight() < 0.25 && !t.blocked, "{t:?}");
        assert_eq!(t.flags, 3);
        let mut f = Trust::default();
        for _ in 0..2 {
            f = f.update(&TripEvidence { impossible_speed: true, ..Default::default() });
        }
        assert!(f.blocked, "two trips at impossible speeds: {f:?}");
    }
}
