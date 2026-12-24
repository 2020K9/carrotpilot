//! Lead departure evidence, ported from
//! `openpilot/kovapilot/longitudinal/lead_restart.py`.
//!
//! kova_leadgo_1207: a stopped radar lead that drives away. kova_jamfix_1223:
//! following the lead off starts at `LEAD_GO_FOLLOW_DEPARTURE_M` (1.5 m) while
//! the "lead departed" alert only keeps `LEAD_GO_DEPARTURE_M` (3 m).
//! kova_drive10_1216: the alert's evidence sees further/wider and keeps its
//! evidence over a farther new radar track number (`follow_farther`).
//! kova_boostgo_1224: following's evidence also counts a lead that never stood
//! (`rolling_baseline`): from its distance in the frame we stood.

/// The stock camera SCC point's track number (opendbc Hyundai
/// `radar_interface.SCC_TRACK_ID`, 0x7F0001A0).
pub const SCC_TRACK_ID: i64 = 2_130_706_848;

pub const STABLE_STOP_NS: i64 = 500_000_000;
pub const DEPARTURE_CONFIRM_NS: i64 = 250_000_000;
pub const MIN_DEPARTURE_M: f64 = 0.8;
pub const MIN_DEPARTURE_MPS: f64 = 0.35;
pub const MAX_STOPPED_LEAD_SPEED_MPS: f64 = 0.25;

/// The lead that leaves while the driving model still says stop (following
/// the lead off): this far beyond where it stood at this speed or more.
pub const LEAD_GO_DEPARTURE_M: f64 = 3.0;
pub const LEAD_GO_DEPARTURE_MPS: f64 = 1.0;
/// kova_jamfix_1223: following the lead off starts here (the alert keeps 3 m).
pub const LEAD_GO_FOLLOW_DEPARTURE_M: f64 = 1.5;
/// kova_drive10_1216: the "lead departed" alert only.
pub const LEAD_GO_ALERT_DEPARTURE_MPS: f64 = 0.5;
pub const LEAD_GO_ALERT_MAX_DISTANCE_M: f64 = 30.0;
pub const LEAD_GO_ALERT_MAX_LATERAL_M: f64 = 1.8;
pub const LEAD_GO_ALERT_SAME_LEAD_M: f64 = 0.5;

/// One lead as the departure evidence sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeadObservation {
    pub track_id: i64,
    pub distance_m: f64,
    pub speed_mps: f64,
    pub sample_ns: i64,
}

#[derive(Clone, Debug)]
pub struct LeadDeparture {
    pub min_departure_m: f64,
    pub min_departure_mps: f64,
    /// A new track number at most `LEAD_GO_ALERT_SAME_LEAD_M` nearer than
    /// the last one seen keeps the evidence (the alert only).
    pub follow_farther: bool,
    /// Before it is armed, the lead's distance in the first observation
    /// standing is a baseline too (a lead that rolls on and never stands);
    /// following the lead off only.
    pub rolling_baseline: bool,
    pub track: Option<LeadObservation>,
    pub stopped_since: Option<i64>,
    pub moving_since: Option<i64>,
    pub baseline_distance: Option<f64>,
    pub armed: bool,
    pub rolling_distance: Option<f64>,
    pub stood: bool,
}

impl LeadDeparture {
    pub fn new(min_departure_m: f64, min_departure_mps: f64) -> Self {
        Self {
            min_departure_m,
            min_departure_mps,
            follow_farther: false,
            rolling_baseline: false,
            track: None,
            stopped_since: None,
            moving_since: None,
            baseline_distance: None,
            armed: false,
            rolling_distance: None,
            stood: false,
        }
    }

    pub fn with_flags(
        min_departure_m: f64,
        min_departure_mps: f64,
        follow_farther: bool,
        rolling_baseline: bool,
    ) -> Self {
        Self {
            follow_farther,
            rolling_baseline,
            ..Self::new(min_departure_m, min_departure_mps)
        }
    }

    pub fn reset(&mut self) {
        self.track = None;
        self.stopped_since = None;
        self.moving_since = None;
        self.baseline_distance = None;
        self.armed = false;
        self.rolling_distance = None;
        self.stood = false;
    }

    pub fn observe(&mut self, lead: Option<LeadObservation>, standing: bool) {
        let first_stand = self.rolling_baseline && standing && !self.stood;
        if standing {
            self.stood = true;
        }
        let Some(lead) = lead else {
            self.track = None;
            self.stopped_since = None;
            self.moving_since = None;
            self.baseline_distance = None;
            self.rolling_distance = None;
            return;
        };
        let new_track = self
            .track
            .is_none_or(|track| lead.track_id != track.track_id);
        if new_track {
            // follow_farther: a new number at or beyond the last one is the same lead.
            let keep = self.follow_farther
                && self
                    .track
                    .is_some_and(|track| lead.distance_m >= track.distance_m - LEAD_GO_ALERT_SAME_LEAD_M);
            if !keep {
                self.stopped_since = None;
                self.moving_since = None;
                self.baseline_distance = None;
                self.rolling_distance = None;
            }
        } else if self
            .track
            .is_some_and(|track| lead.sample_ns <= track.sample_ns)
        {
            return;
        }
        self.track = Some(lead);
        if first_stand && !self.armed {
            self.rolling_distance = Some(lead.distance_m);
        }
        if standing && lead.speed_mps.abs() <= MAX_STOPPED_LEAD_SPEED_MPS {
            if self.stopped_since.is_none() {
                self.stopped_since = Some(lead.sample_ns);
            }
            if lead.sample_ns - self.stopped_since.unwrap_or(lead.sample_ns) >= STABLE_STOP_NS {
                self.armed = true;
                self.baseline_distance = Some(lead.distance_m);
            }
            self.moving_since = None;
        } else {
            self.stopped_since = None;
            // The stand's baseline first, else (rolling_baseline) where the
            // lead was when we stood.
            let baseline = self.baseline_distance.or(self.rolling_distance);
            if let Some(baseline) = baseline {
                if lead.distance_m - baseline >= self.min_departure_m
                    && lead.speed_mps >= self.min_departure_mps
                {
                    if self.moving_since.is_none() {
                        self.moving_since = Some(lead.sample_ns);
                    }
                } else {
                    self.moving_since = None;
                }
            } else {
                self.moving_since = None;
            }
        }
    }

    pub fn moving(&self) -> bool {
        self.track.is_some() && self.moving_since.is_some()
    }

    pub fn confirmed(&self) -> bool {
        self.moving()
            && self.track.is_some_and(|track| {
                self.moving_since
                    .is_some_and(|since| track.sample_ns - since >= DEPARTURE_CONFIRM_NS)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(track: i64, d: f64, v: f64, ns: i64) -> LeadObservation {
        LeadObservation {
            track_id: track,
            distance_m: d,
            speed_mps: v,
            sample_ns: ns,
        }
    }

    #[test]
    fn a_stopped_lead_arms_and_confirms_its_departure() {
        let mut e = LeadDeparture::new(LEAD_GO_DEPARTURE_M, LEAD_GO_DEPARTURE_MPS);
        // Stand still 0.5 s: armed with baseline 10 m.
        e.observe(Some(obs(1, 10.0, 0.0, 0)), true);
        e.observe(Some(obs(1, 10.0, 0.0, 500_000_000)), true);
        assert!(e.armed);
        assert_eq!(e.baseline_distance, Some(10.0));
        // Move 3.0 m at 1 m/s: moving, not yet 0.25 s.
        e.observe(Some(obs(1, 13.0, 1.0, 750_000_000)), true);
        assert!(e.moving());
        assert!(!e.confirmed());
        e.observe(Some(obs(1, 13.2, 1.0, 1_000_000_000)), true);
        assert!(e.confirmed());
    }

    #[test]
    fn a_replaced_number_starts_over_unless_follow_farther_keeps_it() {
        let mut e = LeadDeparture::new(LEAD_GO_DEPARTURE_M, LEAD_GO_DEPARTURE_MPS);
        e.observe(Some(obs(10, 10.0, 0.0, 0)), true);
        e.observe(Some(obs(10, 10.0, 0.0, 500_000_000)), true);
        assert!(e.armed);
        e.observe(Some(obs(11, 13.0, 1.2, 750_000_000)), true);
        assert!(!e.moving(), "a new number starts over");

        let mut alert = LeadDeparture::with_flags(
            LEAD_GO_DEPARTURE_M,
            LEAD_GO_ALERT_DEPARTURE_MPS,
            true,
            false,
        );
        alert.observe(Some(obs(10, 10.0, 0.0, 0)), true);
        alert.observe(Some(obs(10, 10.0, 0.0, 500_000_000)), true);
        // 13.0 >= 10.0 - 0.5: the same lead under a new number.
        alert.observe(Some(obs(11, 13.0, 1.2, 750_000_000)), true);
        assert!(alert.moving());
        alert.observe(Some(obs(11, 13.2, 1.2, 1_000_000_000)), true);
        assert!(alert.confirmed());
        // A nearer new number starts over.
        alert.observe(Some(obs(12, 5.0, 1.2, 1_250_000_000)), true);
        assert!(!alert.moving());
    }

    #[test]
    fn a_rolling_lead_uses_where_it_was_when_we_stood() {
        let mut e = LeadDeparture::with_flags(
            LEAD_GO_FOLLOW_DEPARTURE_M,
            LEAD_GO_DEPARTURE_MPS,
            false,
            true,
        );
        // Never stands: 0.2 m/s (under the stopped speed 0.25).
        e.observe(Some(obs(1, 10.0, 0.2, 0)), true);
        assert_eq!(e.rolling_distance, Some(10.0));
        assert!(!e.armed);
        // 1.5 m beyond where it was, at 1 m/s for 0.25 s.
        e.observe(Some(obs(1, 11.5, 1.0, 250_000_000)), true);
        assert!(e.moving());
        assert!(!e.confirmed());
        e.observe(Some(obs(1, 11.8, 1.0, 500_000_000)), true);
        assert!(e.confirmed());
        // A new number clears the rolling baseline (no new one in this stop).
        e.observe(Some(obs(2, 12.0, 1.0, 750_000_000)), true);
        assert!(!e.moving());
        assert_eq!(e.rolling_distance, None);
    }

    #[test]
    fn follow_departure_starts_at_one_and_a_half_metres() {
        let mut e = LeadDeparture::with_flags(
            LEAD_GO_FOLLOW_DEPARTURE_M,
            LEAD_GO_DEPARTURE_MPS,
            false,
            true,
        );
        e.observe(Some(obs(1, 10.0, 0.0, 0)), true);
        e.observe(Some(obs(1, 10.0, 0.0, 500_000_000)), true);
        // 1.5 m at 1 m/s.
        e.observe(Some(obs(1, 11.5, 1.0, 750_000_000)), true);
        e.observe(Some(obs(1, 12.0, 1.0, 1_000_000_000)), true);
        assert!(e.confirmed());
    }
}
