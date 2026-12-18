//! Launch from a standstill and leaving a turn by driving personality, ported
//! from `openpilot/kovapilot/longitudinal/launch_profile.py` (the `_constrain`
//! path without the `lead_go` candidate split, and without the stopped-lead
//! departure wait: every LAUNCH_PROFILE level has `lead_hold_ns = None`).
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
//!     one that came in.
//!   * creep hold (kova_creephold_1208): rolling under 2 km/h after passing 2
//!     km/h, the stop that comes on is held until it has stayed off 0.5 s too.
//!
//! The result only ever lowers the planner target (min); the planner's stop
//! decision, every deceleration and the lead MPC win as they are.

use crate::personality::Personality;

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

#[derive(Clone, Debug)]
pub struct LaunchProfile {
    reaction: LaunchReaction,
    pub phase: LaunchPhase,
    go_since: Option<i64>,
    idle_since: Option<i64>,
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
}

impl LaunchProfile {
    pub fn new(reaction: LaunchReaction) -> Self {
        Self {
            reaction,
            phase: LaunchPhase::Idle,
            go_since: None,
            idle_since: None,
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
        }
    }

    pub fn for_personality(personality: Personality) -> Self {
        Self::new(crate::personality::launch_profile(personality))
    }

    pub fn set_reaction(&mut self, reaction: LaunchReaction) {
        self.reaction = reaction;
    }

    pub fn reset(&mut self) {
        self.phase = LaunchPhase::Idle;
        self.go_since = None;
        self.idle_since = None;
        self.moved = false;
        self.turning = false;
        self.after_turn = false;
        self.straight_since = None;
        self.stand_release_since = None;
        self.stand_release_from = None;
        self.stand_released = false;
        self.stand_catch_up = false;
        self.creep_armed = false;
        self.creep_holding = false;
        self.creep_stood = false;
    }

    fn stop(&mut self) {
        self.phase = LaunchPhase::Stopped;
        self.go_since = None;
        self.idle_since = None;
        self.moved = false;
        self.turning = false;
        self.after_turn = false;
        self.straight_since = None;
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
        } else if self.turning && lat < TURN_STRAIGHT_LAT_ACCEL && curv < TURN_STRAIGHT_CURVATURE {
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

    pub fn accel_limit(&self, v_ego: f64, previous_accel: f64, dt: f64, lat_accel: Option<f64>) -> f64 {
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
        // lead_hold_ns is None on every current LAUNCH_PROFILE level; a stopped
        // lead's departure wait is not modelled here.
        true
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
        if let Some(result) = self.creep_hold(standing, should_stop, v_ego, previous_accel, now_ns, confirm) {
            return result;
        }
        if confirm <= 0 || should_stop || v_ego >= MOVED_SPEED {
            let base = if should_stop { None } else { self.stand_release_from };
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
            if now_ns - self.stand_release_since.unwrap_or(now_ns) < confirm {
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

    /// The launch state on the planner's target and stop. Returns
    /// `(target_acceleration, should_stop)`.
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
                return (target_accel, should_stop || waits_on_lead);
            }
            self.idle_since = None;
            self.go_since.get_or_insert(now_ns);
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
}
