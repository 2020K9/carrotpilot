//! Launch from a standstill and leaving a turn by driving personality, ported
//! from `openpilot/kovapilot/longitudinal/launch_profile.py` (with the
//! `lead_go` candidate split, kova_leadgo_1207 / kova_leadgob_1223 /
//! kova_leadgo1s_1223 / kova_leadscc_1223 / kova_jamfix_1223 /
//! kova_boostgo_1224, and the go cap of kova_stopgo2_1223).
//!
//! One state for every departure, with or without a lead ahead, and for every
//! turn: stopped -> hold -> ramp -> idle, and turn -> ramp -> idle.
//!   * `stopped`: the car stands while engaged; nothing changes until the
//!     planner wants to move (target > 0, no stop).
//!   * `ramp`: acceleration rises at most `jerk` m/s³ and is at most
//!     `accel_cap`, released linearly to ACCEL_MAX between 20 and 40 km/h.
//!   * `turn`: the car drives through a turn (lateral acceleration ≥ 1 m/s²
//!     or path curvature ≥ 1/50); the ramp limits hold and acceleration is at
//!     most `sqrt(TURN_TOTAL_ACCEL^2 - lateral^2)`. Straight again for 0.5 s
//!     and the turn's reaction is done at 40 km/h.
//!   * standing release confirm (kova_standrelease_1208): standing and
//!     allowed, the stop that comes in must stay off for 0.5 s before the
//!     brakes go; until then the stop request stays on and the target is the
//!     one that came in. While following the lead off the confirm is
//!     `LEAD_GO_STAND_RELEASE_CONFIRM_NS` (0). kova_jamfix_1223.
//!   * creep hold (kova_creephold_1208): rolling under 2 km/h after passing 2
//!     km/h, the stop that comes on is held until it has stayed off 0.5 s too.
//!   * following the lead off (`LeadGoInputs`, kova_leadgo_1207): standing,
//!     the model says stop and the lead left (evidence in `lead_restart`:
//!     1.5 m for following, 3 m on the alert's thresholds for the same track
//!     number, the SCC point to a radar number at most 0.5 m nearer; a rolling
//!     lead from where it was when we stood), with the model path 10 s ahead
//!     over 3 m/s for 0.2 s: the model candidate is left out and the launch
//!     takes the lowest of the others and their stop until the model path is
//!     at or under 3 m/s for 1.0 s, another car comes in, or 40 km/h (then the
//!     model candidate comes back over 0.5 s). The "lead departed" alert only
//!     keeps its own 3 m/0.5 m/s evidence (5 m/s path for a renumbered lead).
//!   * go cap (kova_stopgo2_1223, `go_cap` on only where the runtime turns it
//!     on: Hyundai / Kia CAN-FD with openpilot longitudinal): after the stop
//!     ends and the wheels have not rolled yet, the target is at most
//!     `GO_CAP_ACCEL` (0.3 m/s²) while the launch goes on behind it; the
//!     wheels faster than `GO_CAP_ROLL_SPEED` (0.4 km/h) rise from where the
//!     launch is, `GO_CAP_NS`/rolling back/an uphill end it at once.
//!
//! The result only ever lowers the planner target (min); the planner's stop
//! decision, every deceleration and the lead MPC win as they are.

use crate::lead_restart::{
    LeadDeparture, LeadObservation, LEAD_GO_ALERT_DEPARTURE_MPS, LEAD_GO_DEPARTURE_M,
    LEAD_GO_DEPARTURE_MPS, LEAD_GO_FOLLOW_DEPARTURE_M, MIN_DEPARTURE_M, MIN_DEPARTURE_MPS,
    SCC_TRACK_ID,
};
use crate::personality::Personality;
use crate::stop_go::{rolling_back, uphill, GO_CAP_ACCEL, GO_CAP_NS, GO_CAP_ROLL_SPEED};

pub const ACCEL_MAX: f64 = 2.0;
const RELEASE_SPEED_BP: (f64, f64) = (20.0 / 3.6, 40.0 / 3.6);
const GO_FORGET_NS: i64 = 500_000_000;
/// The car has moved from this speed (the planner's stop speed).
pub const MOVED_SPEED: f64 = 0.3;
/// Stopping from this speed or more, under it the stop that came on once is held.
const CREEP_HOLD_SPEED: f64 = 2.0 / 3.6;
/// Acceleration and lateral acceleration together at most this (m/s²).
const TURN_TOTAL_ACCEL: f64 = 2.0;
const TURN_ENTER_LAT_ACCEL: f64 = 1.0;
const TURN_ENTER_CURVATURE: f64 = 1.0 / 50.0;
const TURN_STRAIGHT_LAT_ACCEL: f64 = 0.5;
const TURN_STRAIGHT_CURVATURE: f64 = 1.0 / 100.0;
const TURN_EXIT_NS: i64 = 500_000_000;

/// Following the lead off: the model path's planned speed 10 s ahead.
pub const LEAD_GO_MODEL_SPEED: f64 = 3.0;
pub const LEAD_GO_MODEL_NS: i64 = 200_000_000;
pub const LEAD_GO_END_SPEED: f64 = 10.0 / 3.6;
pub const LEAD_GO_BLEND_NS: i64 = 500_000_000;
/// kova_leadgo1s_1223: following ends once the path stayed at or under
/// `LEAD_GO_MODEL_SPEED` (or unusable) this long, in the frame that reaches it.
pub const LEAD_GO_PATH_LOST_NS: i64 = 1_000_000_000;
/// kova_leadgob_1223: the base path threshold for the alert only of a lead
/// the follow evidences cannot count in this stop (renumbered as it left).
pub const LEAD_GO_ALERT_MODEL_SPEED: f64 = 5.0;
/// kova_jamfix_1223: the standing release confirm while following the lead off.
pub const LEAD_GO_STAND_RELEASE_CONFIRM_NS: i64 = 0;
/// kova_startsoft_1228 (12-28): behind a radar lead the go cap starts at this.
pub const GO_SOFT_ACCEL: f64 = 0.15;
/// The wheels roll from this speed (0.3 km/h) and the second step starts.
pub const GO_SOFT_MOVE_SPEED: f64 = 0.3 / 3.6;
/// Not rolling this long since the stop went off: up to the go cap anyway.
pub const GO_SOFT_WAIT_NS: i64 = 1_000_000_000;
/// The rise to the go cap (m/s³).
pub const GO_SOFT_JERK: f64 = 0.5;

/// The acceleration rise (m/s³) and cap (m/s² below 20 km/h) in a turn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TurnReaction {
    pub jerk: Option<f64>,
    pub accel_cap: f64,
}

/// `personality_weights.LaunchReaction` (see `personality::launch_profile`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaunchReaction {
    /// Keeps standing this long after the planner first wants to move.
    pub start_hold_ns: i64,
    /// After a stopped lead's confirmed departure; None: no wait on the lead.
    pub lead_hold_ns: Option<i64>,
    /// m/s² at most until the car moves; None: no limit.
    pub creep_accel: Option<f64>,
    /// m/s³ at most while rising; None: no limit.
    pub jerk: Option<f64>,
    /// m/s² at most below 20 km/h (launch, and turn without `turn`).
    pub accel_cap: f64,
    /// The rise and cap from a turn on until done.
    pub turn: Option<TurnReaction>,
    /// Standing, the stop must stay off this long (ns) before the brakes go.
    pub stand_release_confirm_ns: i64,
    /// m/s³ at most after a held stop until the rise catches up (level 1).
    pub stand_release_jerk: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaunchPhase {
    #[default]
    Idle,
    Stopped,
    Hold,
    Ramp,
    Turn,
}

/// `longitudinalPlan.kovaLeadGo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeadGoState {
    #[default]
    None,
    /// The lead left while the model says stop and its path does not go.
    Departed,
    /// Following the lead off without the model candidate (also coming back).
    Following,
}

/// The planner's candidates of this frame apart (kova_leadgo_1207).
#[derive(Clone, Copy, Debug)]
pub struct LeadGoInputs {
    /// The model candidate (after the free road and lane change raises).
    pub model_accel: f64,
    pub model_should_stop: bool,
    /// The lowest other candidate: lead MPC, cruise, speed caps, approach, E1.
    pub others_accel: f64,
    pub others_should_stop: bool,
    /// `modelV2.velocity.x[-1]`, m/s 10 s ahead (NaN: unusable).
    pub model_end_speed: f64,
    /// The lead seen for the "lead departed" alert only (None: none of its own).
    pub alert_lead: Option<LeadObservation>,
}

impl Default for LeadGoInputs {
    fn default() -> Self {
        Self {
            model_accel: 0.,
            model_should_stop: false,
            others_accel: 0.,
            others_should_stop: false,
            model_end_speed: f64::NAN,
            alert_lead: None,
        }
    }
}

/// One frame of the launch state's inputs (the Python `constrain` keywords).
#[derive(Clone, Copy, Debug)]
pub struct LaunchInputs {
    pub lead: Option<LeadObservation>,
    pub allowed: bool,
    pub standing: bool,
    pub v_ego: f64,
    pub should_stop: bool,
    pub target_accel: f64,
    pub previous_accel: f64,
    pub now_ns: i64,
    pub dt: f64,
    pub lat_accel: f64,
    pub curvature: f64,
    pub lead_go: Option<LeadGoInputs>,
    /// The calibrated pitch in degrees (NaN: unknown).
    pub pitch: f64,
    pub rolling_backward: bool,
    /// `stand_creep.creep_travel_m` (not None: a stop crept closer in).
    pub creep_travel_m: Option<f64>,
}

impl LaunchInputs {
    /// The plain launch without a lead split (the before-lead-go call).
    #[allow(clippy::too_many_arguments)]
    pub fn plain(
        allowed: bool,
        standing: bool,
        v_ego: f64,
        should_stop: bool,
        target_accel: f64,
        previous_accel: f64,
        now_ns: i64,
        dt: f64,
        lat_accel: f64,
        curvature: f64,
    ) -> Self {
        Self {
            lead: None,
            allowed,
            standing,
            v_ego,
            should_stop,
            target_accel,
            previous_accel,
            now_ns,
            dt,
            lat_accel,
            curvature,
            lead_go: None,
            pitch: f64::NAN,
            rolling_backward: false,
            creep_travel_m: None,
        }
    }
}

/// `drive_helpers.should_stop`: below 0.3 m/s with a target under 0.1 m/s².
pub fn should_stop_at(v_ego: f64, a_target: f64) -> bool {
    v_ego < 0.3 && a_target < 0.1
}

/// The acceleration left for speeding up while the car takes `lat_accel`
/// m/s² sideways (never negative).
pub fn turn_accel_limit(lat_accel: f64) -> f64 {
    let lat = if lat_accel.is_finite() {
        lat_accel.abs()
    } else {
        0.0
    };
    (TURN_TOTAL_ACCEL * TURN_TOTAL_ACCEL - lat * lat)
        .max(0.0)
        .sqrt()
}

/// A turn starts (or goes on) at this lateral acceleration or path curvature.
pub fn turn_entered(lat_accel: f64, curvature: f64) -> bool {
    let lat = if lat_accel.is_finite() {
        lat_accel.abs()
    } else {
        0.0
    };
    let curv = if curvature.is_finite() {
        curvature.abs()
    } else {
        0.0
    };
    lat >= TURN_ENTER_LAT_ACCEL || curv >= TURN_ENTER_CURVATURE
}

/// The lead seen from where we stood before we crept `travel_m` closer.
fn moved_back(lead: Option<LeadObservation>, travel_m: Option<f64>) -> Option<LeadObservation> {
    match (lead, travel_m) {
        (Some(lead), Some(travel_m)) => Some(LeadObservation {
            distance_m: lead.distance_m + travel_m,
            ..lead
        }),
        _ => lead,
    }
}

#[derive(Clone, Debug)]
pub struct LaunchProfile {
    reaction: LaunchReaction,
    pub phase: LaunchPhase,
    go_since: Option<i64>,
    idle_since: Option<i64>,
    lead_clear_since: Option<i64>,
    moved: bool,
    turning: bool,
    /// In a turn or after it until the state is done.
    pub after_turn: bool,
    straight_since: Option<i64>,
    stand_release_since: Option<i64>,
    stand_release_from: Option<f64>,
    stand_released: bool,
    stand_catch_up: bool,
    creep_armed: bool,
    creep_holding: bool,
    creep_stood: bool,
    departure: LeadDeparture,
    lead_go_departure: LeadDeparture,
    lead_go_alert_departure: LeadDeparture,
    lead_go_same_departure: LeadDeparture,
    lead_go_follow_departure: LeadDeparture,
    lead_go_alerted: bool,
    lead_go_went: bool,
    lead_go_following: bool,
    lead_go_track: Option<i64>,
    lead_go_blend_since: Option<i64>,
    lead_go_blend_from: Option<f64>,
    lead_go_path_lost_since: Option<i64>,
    lead_go_alert: bool,
    lead_go_path_since: Option<i64>,
    lead_go_alert_path_since: Option<i64>,
    lead_go_state: LeadGoState,
    lead_go_model_used: Option<bool>,
    go_cap: bool,
    go_cap_since: Option<i64>,
    go_cap_shadow: Option<f64>,
    go_cap_last_stop: bool,
    /// kova_startsoft_1228: the go cap's first step behind a radar lead.
    go_soft: Option<f64>,
    go_soft_rising: bool,
}

impl LaunchProfile {
    pub fn new(reaction: LaunchReaction) -> Self {
        let mut profile = Self {
            reaction,
            phase: LaunchPhase::Idle,
            go_since: None,
            idle_since: None,
            lead_clear_since: None,
            moved: false,
            turning: false,
            after_turn: false,
            straight_since: None,
            stand_release_since: None,
            stand_release_from: None,
            stand_released: false,
            stand_catch_up: false,
            creep_armed: false,
            creep_holding: false,
            creep_stood: false,
            departure: LeadDeparture::new(MIN_DEPARTURE_M, MIN_DEPARTURE_MPS),
            lead_go_departure: LeadDeparture::new(LEAD_GO_DEPARTURE_M, LEAD_GO_DEPARTURE_MPS),
            lead_go_alert_departure: LeadDeparture::with_flags(
                LEAD_GO_DEPARTURE_M,
                LEAD_GO_ALERT_DEPARTURE_MPS,
                true,
                false,
            ),
            lead_go_same_departure: LeadDeparture::new(
                LEAD_GO_DEPARTURE_M,
                LEAD_GO_ALERT_DEPARTURE_MPS,
            ),
            lead_go_follow_departure: LeadDeparture::with_flags(
                LEAD_GO_FOLLOW_DEPARTURE_M,
                LEAD_GO_DEPARTURE_MPS,
                false,
                true,
            ),
            lead_go_alerted: false,
            lead_go_went: false,
            lead_go_following: false,
            lead_go_track: None,
            lead_go_blend_since: None,
            lead_go_blend_from: None,
            lead_go_path_lost_since: None,
            lead_go_alert: false,
            lead_go_path_since: None,
            lead_go_alert_path_since: None,
            lead_go_state: LeadGoState::None,
            lead_go_model_used: None,
            go_cap: false,
            go_cap_since: None,
            go_cap_shadow: None,
            go_cap_last_stop: false,
            go_soft: None,
            go_soft_rising: false,
        };
        profile.reset();
        profile
    }

    pub fn for_personality(personality: Personality) -> Self {
        Self::new(crate::personality::launch_profile(personality))
    }

    pub fn set_reaction(&mut self, reaction: LaunchReaction) {
        self.reaction = reaction;
    }

    /// kova_stopgo2_1223: the go cap, on only where the runtime turns it on
    /// (Hyundai / Kia CAN-FD with openpilot longitudinal).
    pub fn set_go_cap(&mut self, on: bool) {
        self.go_cap = on;
    }

    pub fn go_cap_on(&self) -> bool {
        self.go_cap
    }

    pub fn lead_go_state(&self) -> LeadGoState {
        self.lead_go_state
    }

    pub fn lead_go_model_used(&self) -> Option<bool> {
        self.lead_go_model_used
    }

    pub fn reset(&mut self) {
        self.phase = LaunchPhase::Idle;
        self.go_since = None;
        self.idle_since = None;
        self.lead_clear_since = None;
        self.moved = false;
        self.turning = false;
        self.after_turn = false;
        self.straight_since = None;
        self.departure.reset();
        self.lead_go_reset();
        self.stand_release_since = None;
        self.stand_release_from = None;
        self.stand_released = false;
        self.stand_catch_up = false;
        self.creep_armed = false;
        self.creep_holding = false;
        self.creep_stood = false;
        self.go_cap_since = None;
        self.go_cap_shadow = None;
        self.go_cap_last_stop = false;
        self.go_soft = None;
        self.go_soft_rising = false;
    }

    fn lead_go_end(&mut self) {
        self.lead_go_following = false;
        self.lead_go_track = None;
        self.lead_go_blend_since = None;
        self.lead_go_blend_from = None;
        self.lead_go_path_lost_since = None;
    }

    fn lead_go_reset(&mut self) {
        self.lead_go_end();
        self.lead_go_alert = false;
        self.lead_go_path_since = None;
        self.lead_go_alert_path_since = None;
        self.lead_go_departure.reset();
        self.lead_go_alert_departure.reset();
        self.lead_go_same_departure.reset();
        self.lead_go_follow_departure.reset();
        self.lead_go_state = LeadGoState::None;
        self.lead_go_model_used = None;
    }

    fn stop(&mut self) {
        self.phase = LaunchPhase::Stopped;
        self.go_since = None;
        self.idle_since = None;
        self.lead_clear_since = None;
        self.moved = false;
        self.turning = false;
        self.after_turn = false;
        self.straight_since = None;
        self.departure.reset();
        self.stand_catch_up = false;
    }

    fn update_turn(&mut self, lat_accel: f64, curvature: f64, now_ns: i64) -> bool {
        let lat = if lat_accel.is_finite() {
            lat_accel.abs()
        } else {
            0.0
        };
        let curv = if curvature.is_finite() {
            curvature.abs()
        } else {
            0.0
        };
        if turn_entered(lat, curv) {
            self.turning = true;
            self.straight_since = None;
        } else if self.turning
            && lat < TURN_STRAIGHT_LAT_ACCEL
            && curv < TURN_STRAIGHT_CURVATURE
        {
            let since = *self.straight_since.get_or_insert(now_ns);
            if now_ns - since >= TURN_EXIT_NS {
                self.turning = false;
                self.straight_since = None;
            }
        } else {
            self.straight_since = None;
        }
        self.turning
    }

    /// (jerk, accel_cap) now: the reaction's `turn` ones from a turn on until
    /// done (after_turn), else the launch ones.
    fn rise_and_cap(&self) -> (Option<f64>, f64) {
        if self.after_turn {
            if let Some(turn) = self.reaction.turn {
                return (turn.jerk, turn.accel_cap);
            }
        }
        (self.reaction.jerk, self.reaction.accel_cap)
    }

    pub fn accel_limit(
        &self,
        v_ego: f64,
        previous_accel: f64,
        dt: f64,
        lat_accel: Option<f64>,
    ) -> f64 {
        let r = &self.reaction;
        let (jerk, accel_cap) = self.rise_and_cap();
        let (low, high) = RELEASE_SPEED_BP;
        let t = ((v_ego - low) / (high - low)).clamp(0.0, 1.0);
        let mut limit = accel_cap + (ACCEL_MAX - accel_cap) * t;
        if let Some(creep) = r.creep_accel {
            if !self.moved {
                limit = limit.min(creep);
            }
        }
        if let Some(lat) = lat_accel {
            limit = limit.min(turn_accel_limit(lat));
        }
        if let Some(jerk) = jerk {
            limit = limit.min(previous_accel.max(0.0) + jerk * dt);
        }
        limit
    }

    fn released(&self, now_ns: i64) -> bool {
        let r = &self.reaction;
        if let Some(go) = self.go_since {
            if now_ns - go < r.start_hold_ns {
                return false;
            }
        }
        if r.lead_hold_ns.is_none() || !self.departure.armed {
            return true;
        }
        self.lead_clear_since
            .is_some_and(|since| now_ns - since >= r.lead_hold_ns.unwrap_or(0))
    }

    fn catch_up_from(&mut self, base: Option<f64>) {
        if base.is_some() && self.reaction.stand_release_jerk.is_some() {
            self.stand_catch_up = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stand_release(
        &mut self,
        standing: bool,
        should_stop: bool,
        v_ego: f64,
        previous_accel: f64,
        now_ns: i64,
    ) -> (bool, Option<f64>) {
        let confirm = self.reaction.stand_release_confirm_ns;
        if let Some(result) =
            self.creep_hold(standing, should_stop, v_ego, previous_accel, now_ns, confirm)
        {
            return result;
        }
        if confirm <= 0 || should_stop || v_ego >= MOVED_SPEED {
            let base = if should_stop {
                None
            } else {
                self.stand_release_from
            };
            self.stand_release_since = None;
            self.stand_release_from = None;
            self.stand_released = false;
            if should_stop {
                self.stand_catch_up = false;
            }
            self.catch_up_from(base);
            return (should_stop, base);
        }
        if self.stand_released {
            return (false, None);
        }
        if standing {
            if self.stand_release_since.is_none() {
                self.stand_release_since = Some(now_ns);
                self.stand_release_from = Some(previous_accel);
            }
            // kova_jamfix_1223: following the lead off waits 0 (lets go in the frame on).
            let wait = if self.lead_go_following {
                LEAD_GO_STAND_RELEASE_CONFIRM_NS
            } else {
                confirm
            };
            if now_ns - self.stand_release_since.unwrap_or(now_ns) < wait {
                return (true, None);
            }
        }
        self.stand_released = true;
        let base = self.stand_release_from.take();
        self.catch_up_from(base);
        (false, base)
    }

    #[allow(clippy::too_many_arguments)]
    fn creep_hold(
        &mut self,
        standing: bool,
        should_stop: bool,
        v_ego: f64,
        previous_accel: f64,
        now_ns: i64,
        confirm: i64,
    ) -> Option<(bool, Option<f64>)> {
        if confirm <= 0 {
            self.creep_armed = false;
            self.creep_holding = false;
            self.creep_stood = false;
            return None;
        }
        if v_ego >= CREEP_HOLD_SPEED {
            self.creep_armed = true;
            if self.creep_holding {
                self.creep_holding = false;
                if !self.creep_stood {
                    self.stand_release_from = None;
                }
                self.creep_stood = false;
            }
            return None;
        }
        if !self.creep_holding {
            if standing {
                self.creep_armed = false;
                return None;
            }
            if !(self.creep_armed && should_stop) {
                return None;
            }
            self.creep_holding = true;
        }
        if should_stop {
            self.stand_release_since = None;
            self.stand_release_from = None;
            self.stand_released = false;
            self.stand_catch_up = false;
            self.creep_stood = false;
            return Some((true, None));
        }
        if self.stand_release_since.is_none() {
            self.stand_release_since = Some(now_ns);
            self.stand_release_from = Some(previous_accel);
        }
        self.creep_stood = self.creep_stood || standing;
        if now_ns - self.stand_release_since.unwrap_or(now_ns) < confirm {
            return Some((true, None));
        }
        self.creep_holding = false;
        self.creep_armed = false;
        self.stand_released = true;
        let base = if self.creep_stood {
            self.stand_release_from.take()
        } else {
            None
        };
        self.stand_release_from = None;
        self.creep_stood = false;
        self.catch_up_from(base);
        Some((false, base))
    }

    /// `SameLeadDeparture.observe`: the same-number evidence goes on over one
    /// change only — the last number the stock camera SCC point, the new one
    /// another — at most `LEAD_GO_ALERT_SAME_LEAD_M` nearer (kova_leadscc_1223).
    fn observe_same_departure(&mut self, lead: Option<LeadObservation>, standing: bool) {
        let follow = lead.is_some_and(|lead| {
            self.lead_go_same_departure
                .track
                .is_some_and(|track| track.track_id == SCC_TRACK_ID)
                && lead.track_id != SCC_TRACK_ID
        });
        self.lead_go_same_departure.follow_farther = follow;
        self.lead_go_same_departure.observe(lead, standing);
        self.lead_go_same_departure.follow_farther = false;
    }

    /// kova_leadgo_1207: the target and stop the launch state takes this frame
    /// when following the lead off (the module text).
    #[allow(clippy::too_many_arguments)]
    fn lead_go_inputs(
        &mut self,
        lead: Option<LeadObservation>,
        inputs: LeadGoInputs,
        allowed: bool,
        standing: bool,
        v_ego: f64,
        should_stop: bool,
        target_accel: f64,
        previous_accel: f64,
        now_ns: i64,
        creep_travel_m: Option<f64>,
    ) -> (f64, bool) {
        self.lead_go_model_used = None;
        let crept = creep_travel_m.is_some();
        if v_ego >= MOVED_SPEED && !crept {
            self.lead_go_alerted = false;
            self.lead_go_went = false;
            self.lead_go_alert = false;
        }
        if !allowed {
            self.lead_go_reset();
            return (target_accel, should_stop);
        }
        if standing
            && !crept
            && (self.phase == LaunchPhase::Idle
                || (matches!(self.phase, LaunchPhase::Ramp | LaunchPhase::Turn) && self.moved))
        {
            self.lead_go_end();
            self.lead_go_departure.reset();
            self.lead_go_alert_departure.reset();
            self.lead_go_same_departure.reset();
            self.lead_go_follow_departure.reset();
        }
        let observing = standing || crept;
        let obs_lead = if crept {
            moved_back(lead, creep_travel_m)
        } else {
            lead
        };
        let obs_alert = if crept {
            moved_back(inputs.alert_lead, creep_travel_m)
        } else {
            inputs.alert_lead
        };
        if observing {
            self.lead_go_departure.observe(obs_lead, true);
            self.lead_go_follow_departure.observe(obs_lead, true);
            self.lead_go_alert_departure.observe(obs_alert, true);
            self.observe_same_departure(obs_alert, true);
        }
        let end_speed = inputs.model_end_speed;
        let path_goes_now = end_speed.is_finite() && end_speed > LEAD_GO_MODEL_SPEED;
        if !path_goes_now {
            self.lead_go_path_since = None;
        } else if self.lead_go_path_since.is_none() {
            self.lead_go_path_since = Some(now_ns);
        }
        let path_goes = path_goes_now
            && now_ns - self.lead_go_path_since.unwrap_or(now_ns) >= LEAD_GO_MODEL_NS;
        let alert_path_now = end_speed.is_finite() && end_speed > LEAD_GO_ALERT_MODEL_SPEED;
        if !alert_path_now {
            self.lead_go_alert_path_since = None;
        } else if self.lead_go_alert_path_since.is_none() {
            self.lead_go_alert_path_since = Some(now_ns);
        }
        let alert_path_goes = alert_path_now
            && now_ns - self.lead_go_alert_path_since.unwrap_or(now_ns) >= LEAD_GO_MODEL_NS;
        let seen = if inputs.alert_lead.is_some() {
            inputs.alert_lead
        } else {
            lead
        };
        if self.lead_go_following || self.lead_go_blend_since.is_some() {
            if seen.is_some_and(|seen| Some(seen.track_id) != self.lead_go_track) {
                self.lead_go_end(); // another car came in: the model as it is, at once
            } else if path_goes_now {
                self.lead_go_path_lost_since = None;
            } else {
                // kova_leadgo1s_1223: the model path stopped again for 1.0 s.
                if self.lead_go_path_lost_since.is_none() {
                    self.lead_go_path_lost_since = Some(now_ns);
                }
                if now_ns - self.lead_go_path_lost_since.unwrap_or(now_ns) >= LEAD_GO_PATH_LOST_NS {
                    self.lead_go_end();
                }
            }
        }
        if !self.lead_go_following
            && self.lead_go_blend_since.is_none()
            && standing
            && inputs.model_should_stop
        {
            let departed =
                self.lead_go_departure.confirmed() || self.lead_go_alert_departure.confirmed();
            let follows = self.lead_go_follow_departure.confirmed()
                || self.lead_go_same_departure.confirmed();
            let counted = self.lead_go_departure.baseline_distance.is_some()
                || self.lead_go_same_departure.baseline_distance.is_some();
            let path_stays = if counted {
                !path_goes
            } else {
                !alert_path_goes
            };
            if path_goes && !self.lead_go_went && follows {
                let evidence = if self.lead_go_same_departure.confirmed() {
                    self.lead_go_same_departure.track
                } else {
                    self.lead_go_follow_departure.track
                };
                self.lead_go_following = true;
                self.lead_go_went = true;
                self.lead_go_alert = false;
                self.lead_go_track = evidence.map(|track| track.track_id);
            } else if path_stays && !self.lead_go_alerted && departed {
                self.lead_go_alerted = true;
                self.lead_go_alert = true;
            }
        }
        if self.lead_go_following && v_ego >= LEAD_GO_END_SPEED {
            // (2) the model candidate comes back over LEAD_GO_BLEND_NS from what we gave.
            self.lead_go_following = false;
            self.lead_go_blend_since = Some(now_ns);
            self.lead_go_blend_from = Some(previous_accel);
        }
        if self
            .lead_go_blend_since
            .is_some_and(|since| now_ns - since >= LEAD_GO_BLEND_NS)
        {
            self.lead_go_end();
        }
        if self.lead_go_following {
            self.lead_go_state = LeadGoState::Following;
            self.lead_go_model_used = Some(false);
            return (inputs.others_accel, inputs.others_should_stop);
        }
        if let Some(blend_since) = self.lead_go_blend_since {
            self.lead_go_state = LeadGoState::Following;
            let mut model = inputs.model_accel;
            let at_end = self.lead_go_blend_from.unwrap_or(previous_accel);
            if model < at_end {
                model =
                    at_end + (now_ns - blend_since) as f64 / LEAD_GO_BLEND_NS as f64 * (model - at_end);
            }
            self.lead_go_model_used = Some(model < inputs.others_accel);
            return (
                inputs.others_accel.min(model),
                inputs.others_should_stop,
            );
        }
        self.lead_go_state = if self.lead_go_alert {
            LeadGoState::Departed
        } else {
            LeadGoState::None
        };
        (target_accel, should_stop)
    }

    fn go_cap_end(&mut self) {
        self.go_cap_since = None;
        self.go_cap_shadow = None;
        self.go_soft = None;
        self.go_soft_rising = false;
    }

    fn go_soft_step(&mut self, v_ego: f64, now_ns: i64, dt: f64) -> Option<f64> {
        let mut soft = self.go_soft?;
        if v_ego > GO_SOFT_MOVE_SPEED
            || self
                .go_cap_since
                .is_some_and(|since| now_ns - since >= GO_SOFT_WAIT_NS)
        {
            self.go_soft_rising = true;
        }
        if self.go_soft_rising {
            soft = (soft + GO_SOFT_JERK * dt).min(GO_CAP_ACCEL);
        }
        if soft >= GO_CAP_ACCEL - 1e-9 {
            self.go_soft = None;
            self.go_soft_rising = false;
            return None;
        }
        self.go_soft = Some(soft);
        Some(soft)
    }

    fn go_cap_apply(&mut self, input: LaunchInputs) -> (f64, bool) {
        let back = rolling_back(input.rolling_backward, input.v_ego);
        let up = uphill(input.pitch);
        if let Some(since) = self.go_cap_since {
            if back || up || input.now_ns - since >= GO_CAP_NS {
                // At once the value without the cap.
                let mut uncapped = input;
                uncapped.previous_accel = self.go_cap_shadow.unwrap_or(input.previous_accel);
                let (out, stop) = self.constrain_launch(uncapped);
                self.go_cap_end();
                self.go_cap_last_stop = stop && input.allowed;
                return (out, stop);
            }
            let soft = self.go_soft_step(input.v_ego, input.now_ns, input.dt);
            if soft.is_none() && input.v_ego > GO_CAP_ROLL_SPEED {
                // The wheels roll: from the value sent at the personality's rise.
                self.go_cap_end();
                if self.reaction.stand_release_jerk.is_some() {
                    self.stand_catch_up = true;
                }
                let (out, stop) = self.constrain_launch(input);
                self.go_cap_last_stop = stop && input.allowed;
                return (out, stop);
            }
            let mut capped = input;
            capped.previous_accel = self.go_cap_shadow.unwrap_or(input.previous_accel);
            let (out, stop) = self.constrain_launch(capped);
            if stop || !input.allowed {
                self.go_cap_end();
                self.go_cap_last_stop = stop && input.allowed;
                return (out, stop);
            }
            self.go_cap_shadow = Some(out);
            self.go_cap_last_stop = false;
            return (out.min(soft.unwrap_or(GO_CAP_ACCEL)), stop);
        }
        let (mut out, stop) = self.constrain_launch(input);
        if self.go_cap_last_stop
            && !stop
            && input.allowed
            && input.v_ego <= GO_CAP_ROLL_SPEED
            && !back
            && !up
        {
            self.go_cap_since = Some(input.now_ns);
            self.go_cap_shadow = Some(out);
            // kova_startsoft_1228: behind a radar lead (an observation; none on
            // a car without a radar) the first step is GO_SOFT_ACCEL.
            self.go_soft = input.lead.map(|_| GO_SOFT_ACCEL);
            self.go_soft_rising = false;
            out = out.min(self.go_soft.unwrap_or(GO_CAP_ACCEL));
        }
        self.go_cap_last_stop = stop && input.allowed;
        (out, stop)
    }

    fn constrain_launch(&mut self, input: LaunchInputs) -> (f64, bool) {
        let (target_accel, should_stop) = match input.lead_go {
            Some(lead_go) => self.lead_go_inputs(
                input.lead,
                lead_go,
                input.allowed,
                input.standing,
                input.v_ego,
                input.should_stop,
                input.target_accel,
                input.previous_accel,
                input.now_ns,
                input.creep_travel_m,
            ),
            None => (input.target_accel, input.should_stop),
        };
        let (out, stop) = self.constrain_core(
            input.lead,
            input.allowed,
            input.standing,
            input.v_ego,
            should_stop,
            target_accel,
            input.previous_accel,
            input.now_ns,
            input.dt,
            input.lat_accel,
            input.curvature,
        );
        if let Some(lead_go) = input.lead_go {
            if self.lead_go_model_used.is_some()
                && !lead_go.model_should_stop
                && lead_go.model_accel >= out
            {
                // (1) the model asks for at least what we give: back from next frame.
                self.lead_go_end();
            }
        }
        (out, stop)
    }

    #[allow(clippy::too_many_arguments)]
    fn constrain_core(
        &mut self,
        lead: Option<LeadObservation>,
        allowed: bool,
        standing: bool,
        v_ego: f64,
        should_stop: bool,
        target_accel: f64,
        previous_accel: f64,
        now_ns: i64,
        dt: f64,
        lat_accel: f64,
        curvature: f64,
    ) -> (f64, bool) {
        if !allowed {
            self.reset();
            return (target_accel, should_stop);
        }
        let (should_stop, release_from) =
            self.stand_release(standing, should_stop, v_ego, previous_accel, now_ns);
        if standing
            && (self.phase == LaunchPhase::Idle
                || (matches!(self.phase, LaunchPhase::Ramp | LaunchPhase::Turn) && self.moved))
        {
            self.stop();
        } else if !standing {
            let turning = self.update_turn(lat_accel, curvature, now_ns);
            if self.phase == LaunchPhase::Idle {
                if !turning {
                    return (target_accel, should_stop);
                }
                // a turn while driving: no launch hold or creep cap
                self.moved = true;
            } else if !turning
                && v_ego >= RELEASE_SPEED_BP.1
                && (!self.after_turn
                    || should_stop
                    || target_accel <= self.accel_limit(v_ego, previous_accel, dt, None))
            {
                // after a turn, done once nothing is cut any more; a launch ends at 40 km/h
                self.reset();
                return (target_accel, should_stop);
            }
            self.phase = if turning {
                LaunchPhase::Turn
            } else {
                LaunchPhase::Ramp
            };
            self.after_turn = self.after_turn || turning;
            if v_ego >= MOVED_SPEED {
                self.moved = true;
            }
        }

        let waits_on_lead = self.reaction.lead_hold_ns.is_some();
        if !waits_on_lead {
            self.departure.reset();
            self.lead_clear_since = None;
        } else if standing {
            self.departure.observe(lead, standing);
            if !self.departure.moving() {
                self.lead_clear_since = None;
            }
        }

        if standing {
            if target_accel <= 0.0 {
                if self.go_since.is_some() {
                    let idle = *self.idle_since.get_or_insert(now_ns);
                    if now_ns - idle >= GO_FORGET_NS {
                        self.go_since = None;
                        self.idle_since = None;
                    }
                }
                self.phase = if self.go_since.is_none() {
                    LaunchPhase::Stopped
                } else {
                    LaunchPhase::Hold
                };
                self.lead_clear_since = None;
                return (
                    target_accel,
                    should_stop || (waits_on_lead && self.departure.armed),
                );
            }
            self.idle_since = None;
            self.go_since.get_or_insert(now_ns);
            if self.departure.confirmed() && self.lead_clear_since.is_none() {
                self.lead_clear_since = Some(now_ns);
            }
            if !self.released(now_ns) {
                self.phase = LaunchPhase::Hold;
                return (0.0, true);
            }
            self.phase = LaunchPhase::Ramp;
        }

        if should_stop {
            return (target_accel, should_stop);
        }
        let turn_lat = if self.phase == LaunchPhase::Turn {
            Some(lat_accel)
        } else {
            None
        };
        let rise_from = release_from.unwrap_or(previous_accel);
        let mut out = target_accel.min(self.accel_limit(v_ego, rise_from, dt, turn_lat));
        if self.stand_catch_up {
            if let Some(jerk) = self.reaction.stand_release_jerk {
                let caught = rise_from.max(0.0) + jerk * dt;
                if caught >= out {
                    self.stand_catch_up = false;
                } else {
                    out = caught;
                }
            }
        }
        let r = &self.reaction;
        let line = if r.creep_accel.is_some() && !self.moved {
            r.creep_accel
        } else {
            None
        };
        let stop = out < target_accel
            && (should_stop_at(v_ego, out) || line.is_some_and(|line| v_ego < 0.3 && out < line));
        (out, stop)
    }

    /// The launch state on the planner's target and stop (without the lead-go
    /// split or go cap). Returns `(target_acceleration, should_stop)`.
    #[allow(clippy::too_many_arguments)]
    pub fn constrain(
        &mut self,
        allowed: bool,
        standing: bool,
        v_ego: f64,
        should_stop: bool,
        target_accel: f64,
        previous_accel: f64,
        now_ns: i64,
        dt: f64,
        lat_accel: f64,
        curvature: f64,
    ) -> (f64, bool) {
        self.constrain_inputs(LaunchInputs::plain(
            allowed,
            standing,
            v_ego,
            should_stop,
            target_accel,
            previous_accel,
            now_ns,
            dt,
            lat_accel,
            curvature,
        ))
    }

    /// `constrain(lead, ..., lead_go, pitch, rolling_backward, creep_travel_m)`:
    /// the launch state with the lead split and, with `go_cap`, the go cap.
    pub fn constrain_inputs(&mut self, input: LaunchInputs) -> (f64, bool) {
        if !self.go_cap {
            return self.constrain_launch(input);
        }
        self.go_cap_apply(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personality::Personality;

    const DT: f64 = 0.05;

    fn profile(p: Personality) -> LaunchProfile {
        LaunchProfile::for_personality(p)
    }

    #[test]
    fn standard_launch_rises_at_two_m_per_s3_and_caps_at_two() {
        let mut l = profile(Personality::Standard);
        let mut now = 0_i64;
        // standing, planner wants 1.5 m/s² → held by the 0.5 s stand-release confirm first
        let mut out = 1.5;
        for i in 0..10 {
            now += 50_000_000;
            let (value, stop) = l.constrain(true, true, 0., false, 1.5, 0., now, DT, 0., 0.);
            assert!(stop, "frame {i}");
            assert_eq!(value, 1.5);
            out = value;
        }
        assert!(out <= 1.5);
        // confirmed (0.5 s after the stop went off): the first moving frame
        // rises 2.0 m/s³ = 0.1 per 50 ms step from the 0 it was held at
        now += 50_000_000;
        let (rising, stop) = l.constrain(true, true, 0., false, 1.5, 0., now, DT, 0., 0.);
        assert!(!stop);
        assert!((rising - 0.1).abs() < 1e-9, "{rising}");
        let mut prev_accel = rising;
        for _ in 0..10 {
            now += 50_000_000;
            (out, _) = l.constrain(true, false, 0.01, false, 1.5, prev_accel, now, DT, 0., 0.);
            prev_accel = out;
        }
        assert!((out - (rising + 10. * 0.1)).abs() < 1e-9, "{out}");
        // after 40 km/h the launch is done and the planner value passes as it is
        now += 1_000_000_000;
        let (out, _) = l.constrain(true, false, 12.0, false, 1.5, 1.5, now, DT, 0., 0.);
        assert_eq!(out, 1.5);
        assert_eq!(l.phase, LaunchPhase::Idle);
    }

    #[test]
    fn a_relaxed_launch_is_limited_to_its_cap_below_20_kph() {
        let mut l = profile(Personality::Relaxed);
        let mut now = 0_i64;
        // Leave the standstill confirm first (standing release needs 0.5 s).
        let mut out = 0.;
        for _ in 0..11 {
            now += 50_000_000;
            (out, _) = l.constrain(true, true, 0., false, 1.5, 0., now, DT, 0., 0.);
        }
        assert!(!l.stand_release_from.is_some() && out > 0., "{out}");
        // Now rolling: 1.3 m/s³ rise from 0: 0.065 per 50 ms step, cap 1.6 at 3 m/s
        let (out, _) = l.constrain(true, false, 3.0, false, 1.5, 0.0, now, DT, 0., 0.);
        assert!(out <= 0.065 + 1e-9, "{out}");
        // A rolling frame outside any launch or turn passes the planner through.
        let mut rolling = profile(Personality::Relaxed);
        let (passthrough, _) = rolling.constrain(true, false, 8.0, false, 1.5, 0.5, now, DT, 0., 0.);
        assert_eq!(passthrough, 1.5);
    }

    #[test]
    fn standing_holds_the_stop_until_it_has_been_off_for_half_a_second() {
        let mut l = profile(Personality::Standard);
        let mut now = 0_i64;
        // The stop goes off: the first 0.5 s keep the stop on and the target as it comes in.
        for i in 0..10 {
            now += 50_000_000;
            let (out, stop) = l.constrain(true, true, 0., false, 0.3, 0., now, DT, 0., 0.);
            assert!(stop, "frame {i}");
            assert_eq!(out, 0.3);
        }
        now += 50_000_000;
        let (out, stop) = l.constrain(true, true, 0., false, 0.3, 0., now, DT, 0., 0.);
        assert!(!stop);
        assert!(out <= 0.3);
        // The stop coming on again restarts the wait.
        now += 50_000_000;
        let (_, stop) = l.constrain(true, true, 0., true, 0.0, 0., now, DT, 0., 0.);
        assert!(stop);
        for _ in 0..9 {
            now += 50_000_000;
            let (_, stop) = l.constrain(true, true, 0., false, 0.3, 0., now, DT, 0., 0.);
            assert!(stop);
        }
    }

    #[test]
    fn a_turn_limits_acceleration_by_lateral_acceleration() {
        let mut l = profile(Personality::Standard);
        let now = 1_000_000_000_i64;
        // In a 1.5 m/s² turn: sqrt(4 - 2.25) = 1.32 m/s²
        let (out, _) = l.constrain(true, false, 8.0, false, 2.0, 2.0, now, DT, 1.5, 1.5 / 64.);
        assert!(out <= turn_accel_limit(1.5) + 1e-9, "{out}");
        assert!(out < 2.0);
        assert_eq!(l.phase, LaunchPhase::Turn);
        assert!(l.after_turn);
    }

    #[test]
    fn disallowed_resets_and_passes_the_planner_through() {
        let mut l = profile(Personality::Standard);
        let now = 1_000_000_000_i64;
        l.constrain(true, false, 5.0, false, 1.0, 0.0, now, DT, 0., 0.);
        let (out, stop) = l.constrain(false, false, 5.0, false, 1.0, 0.0, now, DT, 0., 0.);
        assert_eq!(out, 1.0);
        assert!(!stop);
        assert_eq!(l.phase, LaunchPhase::Idle);
    }

    fn lead(d: f64, v: f64, ns: i64) -> LeadObservation {
        LeadObservation {
            track_id: 7,
            distance_m: d,
            speed_mps: v,
            sample_ns: ns,
        }
    }

    fn follow_inputs(now: i64, lead_obs: LeadObservation, end_speed: f64) -> LaunchInputs {
        LaunchInputs {
            lead: Some(lead_obs),
            allowed: true,
            standing: true,
            v_ego: 0.,
            should_stop: true,
            target_accel: 0.,
            previous_accel: 0.,
            now_ns: now,
            dt: DT,
            lat_accel: 0.,
            curvature: 0.,
            lead_go: Some(LeadGoInputs {
                model_accel: -0.2,
                model_should_stop: true,
                others_accel: 0.35,
                others_should_stop: false,
                model_end_speed: end_speed,
                alert_lead: Some(lead_obs),
            }),
            pitch: f64::NAN,
            rolling_backward: false,
            creep_travel_m: None,
        }
    }

    #[test]
    fn following_the_lead_off_starts_at_1_5_m_and_takes_the_others_candidates() {
        let mut l = profile(Personality::Standard);
        let mut now = 0_i64;
        // Stand with the lead standing still for 0.5 s: arm (baseline 10 m).
        let (out, _) = l.constrain_inputs(follow_inputs(now, lead(10., 0., 0), 0.));
        assert_eq!(out, 0.);
        now += 500_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(10., 0., now), 0.));
        // The lead goes 1.5 m at 1 m/s (follow evidence), the model path goes 3 m/s for 0.2 s.
        now += 250_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(11.5, 1.0, now), 5.0));
        now += 250_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(12.0, 1.0, now), 5.0));
        // Now both are confirmed: following takes the others' candidate (0.35)
        // through the launch ramp (standard 2 m/s³ → 0.1 in the first frame).
        let (first, stop) = l.constrain_inputs(follow_inputs(now + 50_000_000, lead(12.1, 1.0, now + 50_000_000), 5.0));
        assert_eq!(l.lead_go_state(), LeadGoState::Following);
        assert!((first - 0.1).abs() < 1e-9, "{first}");
        assert!(!stop);
        assert_eq!(l.lead_go_model_used(), Some(false));
        let mut prev = first;
        let mut now2 = now + 50_000_000;
        let mut out = first;
        for _ in 0..10 {
            now2 += 50_000_000;
            let mut inp = follow_inputs(now2, lead(12.2, 1.0, now2), 5.0);
            inp.previous_accel = prev;
            (out, _) = l.constrain_inputs(inp);
            prev = out;
        }
        assert!((out - 0.35).abs() < 1e-9, "{out}");
    }

    #[test]
    fn the_alert_only_fires_at_3_m_or_the_own_evidence() {
        let mut l = profile(Personality::Standard);
        let mut now = 0_i64;
        // A lead that went 1.6 m at 0.8 m/s: follow evidence (1 m/s) not met; same-number alert evidence needs 3 m.
        // The model path is under 3 m/s (2 m/s): no following, the alert only.
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(10., 0., 0), 2.0));
        now += 500_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(10., 0., now), 2.0));
        now += 250_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(11.6, 0.8, now), 2.0));
        now += 250_000_000;
        let (_, _) = l.constrain_inputs(follow_inputs(now, lead(11.8, 0.8, now), 2.0));
        assert_eq!(l.lead_go_state(), LeadGoState::None);
        // By 3.0 m (same number, 0.5 m/s threshold) the alert departs.
        now += 1_500_000_000;
        l.constrain_inputs(follow_inputs(now, lead(13.0, 0.8, now), 2.0));
        // Confirm needs 0.25 s (moving_since starts on the 3.0 m frame).
        now += 250_000_000;
        l.constrain_inputs(follow_inputs(now, lead(13.2, 0.8, now), 2.0));
        assert_eq!(l.lead_go_state(), LeadGoState::Departed);
    }

    #[test]
    fn a_rolling_lead_follows_from_where_it_was_when_we_stood() {
        let mut l = profile(Personality::Standard);
        // The lead never stands (0.3 m/s > 0.25): the first standing frame is
        // its rolling baseline and it never arms.
        let mut now = 0_i64;
        for k in 0..5 {
            l.constrain_inputs(follow_inputs(now, lead(10.0 + 0.03 * k as f64, 0.3, now), 5.0));
            now += 100_000_000;
        }
        assert!(!l.lead_go_follow_departure.armed);
        assert_eq!(l.lead_go_follow_departure.rolling_distance, Some(10.0));
        // It rolls on 1.5 m at 1 m/s for 0.25 s and the path goes 3 m/s for 0.2 s.
        now = 500_000_000;
        l.constrain_inputs(follow_inputs(now, lead(11.5, 1.0, now), 5.0));
        now = 750_000_000;
        l.constrain_inputs(follow_inputs(now, lead(11.8, 1.0, now), 5.0));
        assert_eq!(l.lead_go_state(), LeadGoState::Following);
    }

    #[test]
    fn following_ends_when_the_path_stays_under_3_for_one_second() {
        let mut l = profile(Personality::Standard);
        // Start following as above.
        let mut now = 0_i64;
        l.constrain_inputs(follow_inputs(now, lead(10., 0., 0), 0.));
        now += 500_000_000;
        l.constrain_inputs(follow_inputs(now, lead(10., 0., now), 0.));
        now += 250_000_000;
        l.constrain_inputs(follow_inputs(now, lead(11.5, 1.0, now), 5.0));
        now += 250_000_000;
        l.constrain_inputs(follow_inputs(now, lead(12.0, 1.0, now), 5.0));
        now += 50_000_000;
        l.constrain_inputs(follow_inputs(now, lead(12.1, 1.0, now), 5.0));
        assert_eq!(l.lead_go_state(), LeadGoState::Following);
        // Path drops to 2 m/s: a shorter dip (0.5 s) keeps following.
        for _ in 0..10 {
            now += 50_000_000;
            let (out, _) = l.constrain_inputs(follow_inputs(now, lead(12.2, 1.0, now), 2.0));
            assert!(out <= 0.35, "still following at {now}: {out}");
        }
        // Back to 5 m/s resets the clock.
        now += 50_000_000;
        l.constrain_inputs(follow_inputs(now, lead(12.3, 1.0, now), 5.0));
        // Now 1.0 s under: ends in the frame that reaches 1.0 s.
        for _ in 0..21 {
            now += 50_000_000;
            l.constrain_inputs(follow_inputs(now, lead(12.4, 1.0, now), 2.0));
        }
        assert_eq!(l.lead_go_state(), LeadGoState::None, "ended after 1.0 s");
        // The model candidate is back (the launch takes the planner target).
        let (out, _) = l.constrain_inputs(follow_inputs(now + 50_000_000, lead(12.5, 1.0, now + 50_000_000), 2.0));
        assert_eq!(out, 0.);
    }

    #[test]
    fn the_go_cap_caps_0_3_until_the_wheels_roll_and_releases() {
        let mut l = profile(Personality::Standard);
        l.set_go_cap(true);
        let mut now = 0_i64;
        // Stand with stop off: 0.5 s confirm holds, then the frame that lets go
        // is capped at 0.3.
        let mut capped_frames = 0;
        let mut out = 0.;
        let mut prev = 0.;
        for i in 0..20 {
            now += 50_000_000;
            let (value, _stop) = l.constrain_inputs(LaunchInputs::plain(
                true, true, 0., false, 1.5, prev, now, DT, 0., 0.,
            ));
            out = value;
            prev = value;
            if i >= 10 && value <= GO_CAP_ACCEL + 1e-9 {
                capped_frames += 1;
            }
        }
        assert!(capped_frames >= 5, "frames capped: {capped_frames}");
        assert!(out <= GO_CAP_ACCEL + 1e-9, "{out}");
        // Wheels roll (0.2 m/s > 0.4 km/h): the cap ends, rising from where the
        // launch is at the personality rise (≤ 1.5).
        now += 50_000_000;
        let (uncapped, _) = l.constrain_inputs(LaunchInputs::plain(
            true, false, 0.2, false, 1.5, out, now, DT, 0., 0.,
        ));
        assert!(uncapped > out, "{uncapped} vs {out}");
        assert!(l.go_cap_shadow.is_none());
        // A new stop and an uphill: no cap.
        let mut up = profile(Personality::Standard);
        up.set_go_cap(true);
        let mut now = 0_i64;
        // In 21 frames (1.05 s) the ramp has risen to ~1.0; uphill must have no cap (> 0.3).
        let mut out = 0.;
        let mut prev = 0.;
        for _ in 0..21 {
            now += 50_000_000;
            let mut input = LaunchInputs::plain(true, true, 0., false, 1.5, prev, now, DT, 0., 0.);
            input.pitch = 2.0;
            (out, _) = up.constrain_inputs(input);
            prev = out;
        }
        assert!(out > GO_CAP_ACCEL + 0.3, "no cap on an uphill: {out}");
    }

    #[test]
    fn the_go_cap_starts_at_0_15_behind_a_radar_lead_then_rises() {
        let mut l = profile(Personality::Standard);
        l.set_go_cap(true);
        let mut now = 0_i64;
        let mut prev = 0.;
        let mut first_capped = None;
        for _ in 0..30 {
            now += 50_000_000;
            let mut input = LaunchInputs::plain(true, true, 0., false, 1.5, prev, now, DT, 0., 0.);
            input.lead = Some(LeadObservation {
                track_id: 1,
                distance_m: 10.0,
                speed_mps: 0.0,
                sample_ns: now,
            });
            let (value, _stop) = l.constrain_inputs(input);
            prev = value;
            if l.go_cap_since.is_some() {
                first_capped.get_or_insert(value);
                if first_capped.is_some() && l.go_soft_rising {
                    break;
                }
            }
        }
        let first = first_capped.expect("go cap armed");
        assert!(first <= GO_SOFT_ACCEL + 1e-9, "{first}");
        // After GO_SOFT_WAIT_NS standing it rises at 0.5 m/s³ to 0.3.
        let mut last = 0.;
        for _ in 0..10 {
            now += 50_000_000;
            let mut input = LaunchInputs::plain(true, true, 0., false, 1.5, prev, now, DT, 0., 0.);
            input.lead = Some(LeadObservation {
                track_id: 1,
                distance_m: 10.0,
                speed_mps: 0.0,
                sample_ns: now,
            });
            let (value, _stop) = l.constrain_inputs(input);
            prev = value;
            last = value;
        }
        assert!(last > GO_SOFT_ACCEL && last <= GO_CAP_ACCEL + 1e-9, "{last}");
    }

    #[test]
    fn following_lets_go_with_zero_stand_release_confirm() {
        let mut l = profile(Personality::Standard);
        let mut now = 0_i64;
        // Arm/follow as in the following test.
        l.constrain_inputs(follow_inputs(now, lead(10., 0., 0), 0.));
        now += 500_000_000;
        l.constrain_inputs(follow_inputs(now, lead(10., 0., now), 0.));
        now += 250_000_000;
        l.constrain_inputs(follow_inputs(now, lead(11.5, 1.0, now), 5.0));
        now += 250_000_000;
        l.constrain_inputs(follow_inputs(now, lead(12.0, 1.0, now), 5.0));
        now += 50_000_000;
        l.constrain_inputs(follow_inputs(now, lead(12.1, 1.0, now), 5.0));
        assert!(l.lead_go_following);
        // While following, stand release confirm is 0: the frame the stop is off
        // lets go (no 0.5 s wait).
        let mut inputs = follow_inputs(now + 50_000_000, lead(12.2, 1.0, now + 50_000_000), 5.0);
        inputs.should_stop = false;
        inputs.target_accel = 0.35;
        let (out, stop) = l.constrain_inputs(inputs);
        assert!(!stop, "let go in that frame");
        assert!(out > 0.0, "{out}");
    }
}
