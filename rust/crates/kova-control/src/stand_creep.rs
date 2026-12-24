//! Creep closer to a stopped lead, ported from
//! `openpilot/kovapilot/longitudinal/stand_creep.py` (kova_jamfix_1223).
//!
//! At a standstill behind a stopped radar lead the driving model says stop
//! where it sees fit (6.2 m in the middle of a 12/23 log, 4.1-9.4 m); Hyundai
//! / Kia CAN-FD with openpilot longitudinal and a radar creep up to
//! `STAND_CREEP_TARGET_M` of the gap level (closest 2.0, standard 2.5,
//! relaxed 3.0, more relaxed 3.5 m) while:
//!   * the launch state's allowed frame and no button event, our speed under
//!     `CREEP_SPEED` (3 km/h), the frame before `kovaLeadGo` 0;
//!   * `radarState.leadOne` a radar lead, standing (|vLead| under 0.25 m/s)
//!     for 0.5 s on the same track number; the model lead (leadsV3[0], prob
//!     over 0.5) within 1.5 m of it (its x - RADAR_TO_CAMERA); no hard brake
//!     restore;
//!   * to start: we stand, dRel over the target + 1.0 m, at most 2 creeps
//!     since our speed last passed `CREEP_SPEED`; to go on: dRel over the
//!     target + 0.3 m, the same track, and we have not stood again since we
//!     moved in it.
//! The creep candidate is at most `CREEP_ACCEL` (0.3 m/s²), rising at most
//! `CREEP_JERK`, going to the speed `sqrt(2 * CREEP_DECEL * left + aim)` seen
//! `CREEP_LOOKAHEAD_S` ahead, at most `CREEP_SPEED_AIM`, over
//! `CREEP_SPEED_TAU`. The end: any condition broken → the end ramp with the
//! stop on (`min(a_prev, 0)` down at `END_JERK` to `END_ACCEL`, never above
//! the others); a driver pedal, a button or disengaging end it at once.
//! The stop after it keeps the target as the MPC stop distance for that lead
//! (`stop_distance`; through a radar dropout under `HELD_LOST_NS` or a new
//! number at the same place), back to the frame's over
//! `STOP_DISTANCE_BACK_NS` once our speed passes `CREEP_SPEED`; the lead-go
//! evidences see the lead from where we stood (`creep_travel_m`).
//!
//! This module is the decision state machine only: the planner adapter does
//! not wire it yet (the Rust plannerd has no MPC stop-distance input for it).

use crate::launch::LeadGoState;
use crate::personality::Personality;
use crate::stop_go::{stop_go_available, GO_CAP_ACCEL};

/// `radard.py` RADAR_TO_CAMERA (1.52 m).
pub const RADAR_TO_CAMERA: f64 = 1.52;

/// The stop distance after creeping by gap level.
pub fn creep_target(personality: Personality) -> f64 {
    match personality {
        Personality::Aggressive => 2.0,
        Personality::Standard => 2.5,
        Personality::Relaxed => 3.0,
        Personality::MoreRelaxed => 3.5,
    }
}

pub const CREEP_SPEED: f64 = 3.0 / 3.6;
pub const CREEP_ACCEL: f64 = GO_CAP_ACCEL;
pub const CREEP_JERK: f64 = 0.5;
pub const CREEP_SPEED_TAU: f64 = 1.0;
pub const CREEP_SPEED_AIM: f64 = 0.75;
pub const CREEP_DECEL: f64 = 0.3;
pub const CREEP_AIM_M: f64 = 0.1;
pub const CREEP_LOOKAHEAD_S: f64 = 0.5;
pub const LEAD_STOPPED_SPEED: f64 = 0.25;
pub const LEAD_STOPPED_NS: i64 = 500_000_000;
pub const MODEL_LEAD_PROB: f64 = 0.5;
pub const MODEL_RADAR_MATCH_M: f64 = 1.5;
pub const START_MARGIN_M: f64 = 1.0;
pub const END_MARGIN_M: f64 = 0.3;
pub const MAX_PER_STOP: i32 = 2;
pub const END_JERK: f64 = 1.0;
pub const END_ACCEL: f64 = -0.5;
pub const STOP_DISTANCE_BACK_NS: i64 = 2_000_000_000;
pub const HELD_LOST_NS: i64 = 1_000_000_000;
pub const HELD_SAME_PLACE_M: f64 = 0.5;

/// Hyundai / Kia CAN-FD with openpilot longitudinal and a radar.
pub fn creep_car(brand: &str, flags: u32, openpilot_longitudinal: bool, radar_unavailable: bool) -> bool {
    stop_go_available(brand, flags, openpilot_longitudinal) && !radar_unavailable
}

/// `model_matches`: the model lead sees the radar lead (prob over 0.5 and its
/// x - RADAR_TO_CAMERA within 1.5 m of dRel).
pub fn model_matches(prob: f64, x0: Option<f64>, d_rel: f64) -> bool {
    if prob <= MODEL_LEAD_PROB {
        return false;
    }
    let Some(x0) = x0 else {
        return false;
    };
    let x = x0 - RADAR_TO_CAMERA;
    x.is_finite() && (x - d_rel).abs() <= MODEL_RADAR_MATCH_M
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LeadInput {
    pub present: bool,
    pub radar: bool,
    pub radar_track_id: i32,
    pub d_rel: f64,
    pub v_lead: f64,
}

/// The radar lead's fields as `stand_creep` reads them.
impl LeadInput {
    fn standing_now(&self) -> bool {
        self.present
            && self.radar
            && self.v_lead.is_finite()
            && self.v_lead.abs() < LEAD_STOPPED_SPEED
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CreepInputs {
    pub lead: LeadInput,
    /// `modelV2.leadsV3[0]` (None: no model lead).
    pub model_lead_prob: Option<f64>,
    pub model_lead_x0: Option<f64>,
    pub buttons: bool,
    pub allowed: bool,
    pub standing: bool,
    pub v_ego: f64,
    pub personality: Personality,
    pub lead_go_state: LeadGoState,
    pub restoring: bool,
    pub a_prev: f64,
    pub normal_stop_distance: f64,
    pub now_ns: i64,
}

#[derive(Clone, Debug)]
pub struct StandCreep {
    enabled: bool,
    dt: f64,
    count: i32,
    pub active: bool,
    pub ending: bool,
    pub cap: f64,
    pub end_accel: f64,
    pub track: Option<i32>,
    pub target: Option<f64>,
    pub moved: bool,
    pub stop_distance: Option<f64>,
    pub creep_travel_m: Option<f64>,
    pub travel: f64,
    pub in_stop: bool,
    held_track: Option<i32>,
    held_d: Option<f64>,
    held_lost_since: Option<i64>,
    back_since: Option<i64>,
    lead_stopped_since: Option<i64>,
    lead_stopped_track: Option<i32>,
    pub reason: &'static str,
}

impl StandCreep {
    pub fn new(enabled: bool, dt: f64) -> Self {
        let mut creep = Self {
            enabled,
            dt,
            count: 0,
            active: false,
            ending: false,
            cap: 0.0,
            end_accel: 0.0,
            track: None,
            target: None,
            moved: false,
            stop_distance: None,
            creep_travel_m: None,
            travel: 0.0,
            in_stop: false,
            held_track: None,
            held_d: None,
            held_lost_since: None,
            back_since: None,
            lead_stopped_since: None,
            lead_stopped_track: None,
            reason: "off",
        };
        creep.off();
        creep
    }

    fn off(&mut self) {
        self.active = false;
        self.ending = false;
        self.cap = 0.0;
        self.end_accel = 0.0;
        self.track = None;
        self.target = None;
        self.moved = false;
        self.stop_distance = None;
        self.creep_travel_m = None;
        self.travel = 0.0;
        self.in_stop = false;
        self.held_track = None;
        self.held_d = None;
        self.held_lost_since = None;
        self.back_since = None;
        self.lead_stopped_since = None;
        self.lead_stopped_track = None;
        self.reason = "off";
    }

    fn lead_standing(&mut self, lead: LeadInput, now_ns: i64) -> bool {
        if !lead.standing_now() {
            self.lead_stopped_since = None;
            self.lead_stopped_track = None;
            return false;
        }
        if self.lead_stopped_track != Some(lead.radar_track_id) || self.lead_stopped_since.is_none()
        {
            self.lead_stopped_since = Some(now_ns);
            self.lead_stopped_track = Some(lead.radar_track_id);
        }
        now_ns - self.lead_stopped_since.unwrap_or(now_ns) >= LEAD_STOPPED_NS
    }

    pub fn update(&mut self, i: CreepInputs) {
        if !self.enabled {
            return;
        }
        if !i.allowed || !i.v_ego.is_finite() {
            self.off();
            self.reason = "not allowed";
            return;
        }
        if i.v_ego > CREEP_SPEED && !self.active && !self.ending {
            self.count = 0; // the stop is over
        }
        let lead = i.lead;
        let target = creep_target(i.personality);
        let standing_lead = self.lead_standing(lead, i.now_ns);
        let same = self.track.is_some()
            && lead.present
            && lead.radar
            && Some(lead.radar_track_id) == self.track;
        let matches = lead.present
            && model_matches(
                i.model_lead_prob.unwrap_or(0.0),
                i.model_lead_x0,
                lead.d_rel,
            );
        let buttons = i.buttons;
        let mut first_start = false;

        if self.active {
            let mut why: Option<&'static str> = None;
            if buttons {
                why = Some("button");
            } else if !(lead.present && lead.radar) {
                why = Some("radar lead gone");
            } else if !same {
                why = Some("another track");
            } else if !(lead.v_lead.is_finite() && lead.v_lead.abs() < LEAD_STOPPED_SPEED) {
                why = Some("lead moves");
            } else if !matches {
                why = Some("model lead apart");
            } else if i.v_ego >= CREEP_SPEED {
                why = Some("speed");
            } else if i.lead_go_state != LeadGoState::None {
                why = Some("lead go");
            } else if i.restoring {
                why = Some("restore");
            } else if lead.d_rel <= self.target.unwrap_or(0.) + END_MARGIN_M {
                why = Some("reached");
            } else if self.moved && i.standing {
                why = Some("stood again");
            }
            if why.is_none() {
                self.moved = self.moved || i.v_ego >= 0.3;
                let left = lead.d_rel
                    - (self.target.unwrap_or(0.) + CREEP_AIM_M)
                    - i.v_ego.max(0.0) * CREEP_LOOKAHEAD_S;
                let v_aim = CREEP_SPEED_AIM.min((2.0 * CREEP_DECEL * left.max(0.0)).sqrt());
                let want = (v_aim - i.v_ego) / CREEP_SPEED_TAU;
                let raised = (self.cap + CREEP_JERK * self.dt).min(want.max(self.cap - END_JERK * self.dt));
                self.cap = CREEP_ACCEL.min(END_ACCEL.max(raised));
                self.reason = "creeping";
            } else {
                self.active = false;
                self.reason = match why {
                    Some("button") => "end: button",
                    Some("radar lead gone") => "end: radar lead gone",
                    Some("another track") => "end: another track",
                    Some("lead moves") => "end: lead moves",
                    Some("model lead apart") => "end: model lead apart",
                    Some("speed") => "end: speed",
                    Some("lead go") => "end: lead go",
                    Some("restore") => "end: restore",
                    Some("reached") => "end: reached",
                    Some("stood again") => "end: stood again",
                    _ => "end",
                };
                if buttons {
                    self.ending = false;
                } else if !i.standing {
                    self.ending = true;
                    self.end_accel = i.a_prev.min(0.0);
                }
            }
        } else if self.ending {
            if i.standing {
                self.ending = false;
            } else {
                self.end_accel = END_ACCEL.max(self.end_accel - END_JERK * self.dt);
            }
        }
        if !self.active && !self.ending {
            let mut why: Option<&'static str> = None;
            if !target.is_finite() {
                why = Some("gap level");
            } else if !i.standing {
                why = Some("not standing");
            } else if buttons {
                why = Some("button");
            } else if i.v_ego >= CREEP_SPEED {
                why = Some("speed");
            } else if i.lead_go_state != LeadGoState::None {
                why = Some("lead go");
            } else if !(lead.present && lead.radar) {
                why = Some("no radar lead");
            } else if !standing_lead {
                why = Some("lead not standing 0.5 s");
            } else if !matches {
                why = Some("model lead apart");
            } else if i.restoring {
                why = Some("restore");
            } else if lead.d_rel <= target + START_MARGIN_M {
                why = Some("close enough");
            } else if self.count >= MAX_PER_STOP {
                why = Some("twice");
            }
            if why.is_none() {
                self.active = true;
                self.moved = false;
                self.cap = 0.0;
                self.track = Some(lead.radar_track_id);
                self.target = Some(target);
                self.count += 1;
                first_start = !self.in_stop || self.back_since.is_some();
                if first_start {
                    self.in_stop = true;
                    self.travel = 0.0;
                    self.back_since = None;
                }
                self.held_track = self.track;
                self.held_d = Some(lead.d_rel);
                self.held_lost_since = None;
                self.reason = "start";
            } else if !self.reason.starts_with("end") {
                self.reason = why.unwrap_or(self.reason);
            }
        }

        // The crept stop: our travel since we stood and the MPC stop distance
        // for that lead (same track, or a new number at the same place, through
        // a dropout under HELD_LOST_NS), back over STOP_DISTANCE_BACK_NS once
        // our speed passes CREEP_SPEED.
        if self.in_stop {
            let held;
            if lead.present
                && lead.radar
                && (Some(lead.radar_track_id) == self.held_track
                    || self
                        .held_d
                        .is_some_and(|held_d| (lead.d_rel - held_d).abs() <= HELD_SAME_PLACE_M))
            {
                self.held_track = Some(lead.radar_track_id);
                self.held_d = Some(lead.d_rel);
                self.held_lost_since = None;
                held = true;
            } else if !(lead.present && lead.radar) {
                if self.held_lost_since.is_none() {
                    self.held_lost_since = Some(i.now_ns);
                }
                held = i.now_ns - self.held_lost_since.unwrap_or(i.now_ns) < HELD_LOST_NS;
            } else {
                held = false;
            }
            if i.v_ego >= CREEP_SPEED && self.back_since.is_none() {
                self.back_since = Some(i.now_ns);
            }
            let back = self
                .back_since
                .map_or(0.0, |since| (i.now_ns - since) as f64 / STOP_DISTANCE_BACK_NS as f64);
            if !held || back >= 1.0 {
                self.in_stop = false;
                self.held_track = None;
                self.held_d = None;
                self.travel = 0.0;
                self.back_since = None;
            } else {
                self.travel += i.v_ego.max(0.0) * self.dt;
                self.stop_distance = Some(
                    self.target.unwrap_or(0.)
                        + (i.normal_stop_distance - self.target.unwrap_or(0.)) * back,
                );
                self.creep_travel_m = if self.back_since.is_none() && !first_start {
                    Some(self.travel)
                } else {
                    None
                };
                return;
            }
        }
        self.stop_distance = None;
        self.creep_travel_m = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personality::Personality;

    fn lead(d: f64, v: f64, id: i32) -> LeadInput {
        LeadInput {
            present: true,
            radar: true,
            radar_track_id: id,
            d_rel: d,
            v_lead: v,
        }
    }

    fn inputs(lead: LeadInput, now_ns: i64) -> CreepInputs {
        CreepInputs {
            lead,
            model_lead_prob: Some(0.9),
            model_lead_x0: Some(lead.d_rel + RADAR_TO_CAMERA),
            buttons: false,
            allowed: true,
            standing: true,
            v_ego: 0.0,
            personality: Personality::Standard,
            lead_go_state: LeadGoState::None,
            restoring: false,
            a_prev: 0.0,
            normal_stop_distance: 6.0,
            now_ns,
        }
    }

    #[test]
    fn target_distances_follow_the_gap_level() {
        assert_eq!(creep_target(Personality::Aggressive), 2.0);
        assert_eq!(creep_target(Personality::Standard), 2.5);
        assert_eq!(creep_target(Personality::Relaxed), 3.0);
        assert_eq!(creep_target(Personality::MoreRelaxed), 3.5);
        assert!(!creep_car("hyundai", 0, true, false));
        assert!(creep_car("hyundai", crate::stop_go::HYUNDAI_CANFD_FLAG, true, false));
        assert!(!creep_car("hyundai", crate::stop_go::HYUNDAI_CANFD_FLAG, true, true));
    }

    #[test]
    fn the_model_lead_must_be_the_radar_lead() {
        assert!(model_matches(0.9, Some(10.0 + RADAR_TO_CAMERA), 10.0));
        assert!(!model_matches(0.5, Some(10.0 + RADAR_TO_CAMERA), 10.0));
        assert!(!model_matches(0.9, Some(12.0 + RADAR_TO_CAMERA), 10.0));
        assert!(!model_matches(0.9, None, 10.0));
    }

    #[test]
    fn a_standing_radar_lead_lets_it_creep_up_to_the_target() {
        let mut creep = StandCreep::new(true, 0.05);
        let l = lead(6.0, 0.0, 42);
        let mut now = 0_i64;
        // Lead standing 0.5 s → next frame starts.
        creep.update(inputs(l, now));
        assert!(!creep.active);
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active, "{}", creep.reason);
        assert_eq!(creep.track, Some(42));
        assert_eq!(creep.target, Some(2.5));
        assert_eq!(creep.count, 1);
        // It creeps at most 0.3; the cap rises at 0.5 m/s³.
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(creep.cap > 0.0 && creep.cap <= CREEP_ACCEL, "{}", creep.cap);
        // dRel reaches target + 0.3 → the end ramp with the stop on.
        let close = lead(2.8, 0.0, 42);
        now += 50_000_000;
        let mut i = inputs(close, now);
        i.standing = false;
        i.v_ego = 0.2;
        i.a_prev = 0.1;
        creep.update(i);
        assert!(!creep.active);
        assert!(creep.ending);
        assert!(creep.end_accel <= 0.1);
        // The end ramp falls at 1.0 m/s³ from min(a_prev, 0) = 0 to -0.5.
        i.now_ns += 50_000_000;
        creep.update(i);
        assert!((creep.end_accel - (-0.05)).abs() < 1e-9, "{}", creep.end_accel);
        assert!(!creep.active && creep.ending);
    }

    #[test]
    fn a_crept_stop_keeps_the_travel_and_stop_distance() {
        let mut creep = StandCreep::new(true, 0.05);
        let l = lead(6.0, 0.0, 42);
        let mut now = 0_i64;
        creep.update(inputs(l, now));
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active);
        // The frame after the first start: travel accumulates (0.1 m/s * 0.05 s).
        now += 50_000_000;
        let mut i = inputs(lead(5.5, 0.0, 42), now);
        i.standing = false;
        i.v_ego = 0.2;
        creep.update(i);
        assert!(creep.active, "{}", creep.reason);
        assert!(creep.travel > 0.0 && creep.travel <= 0.2 * 0.05 + 1e-9, "{}", creep.travel);
        // The MPC stop distance is the target while creeping.
        assert_eq!(creep.stop_distance, Some(2.5));
        assert!(creep.creep_travel_m.is_some());
    }

    #[test]
    fn at_most_two_creeps_per_stop() {
        let mut creep = StandCreep::new(true, 0.05);
        let l = lead(6.0, 0.0, 42);
        let mut now = 0_i64;
        // First creep.
        creep.update(inputs(l, now));
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active);
        assert_eq!(creep.count, 1);
        // End it with a button (no end ramp) and start a second.
        now += 50_000_000;
        let mut stop = inputs(l, now);
        stop.buttons = true;
        creep.update(stop);
        assert!(!creep.active && !creep.ending);
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(creep.active);
        assert_eq!(creep.count, 2);
        // End again, third start refused.
        now += 50_000_000;
        let mut stop = inputs(l, now);
        stop.buttons = true;
        creep.update(stop);
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(!creep.active);
        assert_eq!(creep.count, 2);
        // Speed over 3 km/h and standing again: the stop is over, count reset.
        now += 50_000_000;
        let mut moving = inputs(l, now);
        moving.standing = false;
        moving.v_ego = 1.5;
        creep.update(moving);
        assert_eq!(creep.count, 0);
    }
}
