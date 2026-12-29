//! Creep closer to a stopped lead, ported from
//! `openpilot/kovapilot/longitudinal/stand_creep.py` through kova_stoptakeover2_1228
//! (12-28). Covers the 12-24 evening natural-stop/rolling-in updates
//! (kova_creepgo_1224, kova_creepgo2_1224, kova_creepgo3_1224, kova_creepgo4_1224)
//! and every 12-28 change on top of them (kova_stopsmooth_1228,
//! kova_startsoft_1228, kova_stoptakeover_1228, kova_stoptakeover2_1228).
//!
//! This module is the decision state machine only: the planner adapter does
//! not wire it yet (the Rust plannerd has no MPC stop-distance input for it).

use crate::launch::{
    LeadGoState, GO_SOFT_ACCEL, GO_SOFT_MOVE_SPEED, GO_SOFT_WAIT_NS,
};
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

// kova_creepgo_1224 / kova_creepgo2_1224 / kova_creepgo3_1224 / kova_creepgo4_1224
pub const ROLL_NEAR_M: f64 = 3.0;
pub const CREEP_RELEASE_JERK: f64 = 3.0;
pub const ROLL_LEAD_LAG_S: f64 = 0.25;
pub const ROLL_LEAD_STANDING_SHARE: f64 = 0.9;
pub const GLIDE_SPEED: f64 = 20.0 / 3.6;
pub const GLIDE_FAR_DECEL: f64 = 0.8;
pub const GLIDE_START_MARGIN_M: f64 = 0.3;
pub const GLIDE_AIM_M: f64 = 0.1;
pub const GLIDE_LOOKAHEAD_S: f64 = 0.3;
pub const GLIDE_TAIL_SPEED: f64 = 0.45;
pub const GLIDE_TAIL_DECEL: f64 = 0.2;
pub const GLIDE_TAIL_MIN: f64 = 0.05;
pub const GLIDE_STOOD_SPEED: f64 = 0.001;
pub const GLIDE_STOOD_S: f64 = 0.25;

// kova_stopsmooth_1228 / kova_startsoft_1228 / kova_stoptakeover_1228 / kova_stoptakeover2_1228
pub const GLIDE_RELEASE_JERK: f64 = 1.0;
pub const GLIDE_BLEND_HIGH_M: f64 = 0.7;
pub const GLIDE_BLEND_LOW_M: f64 = 0.3;
pub const GLIDE_LEFT_MIN_M: f64 = 0.05;
pub const CREEP_SAFE_SPEED: f64 = 6.0 / 3.6;
pub const CREEP_JUMP_LOOK_S: f64 = 0.1;
pub const TAKEN_MOVE_NS: i64 = LEAD_STOPPED_NS;
pub const TAKEN_POS_NS: i64 = 1_000_000_000;
pub const TAKEN_POS_MAX_M: f64 = 0.15;
pub const TAKEN_AIM_M: f64 = 0.0;
pub const TAKEN_TAIL_MIN: f64 = 0.075;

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

/// kova_creepgo2_1224 (B): rolling in, the lead stands by its radar speed or
/// with our deceleration's share taken out.
pub fn roll_lead_standing(v_lead: f64, a_ego: f64) -> bool {
    if !v_lead.is_finite() {
        return false;
    }
    let a = if a_ego.is_finite() { a_ego.min(0.0) } else { 0.0 };
    v_lead.abs() < LEAD_STOPPED_SPEED
        || (v_lead - ROLL_LEAD_LAG_S * a).abs() < LEAD_STOPPED_SPEED
}

/// kova_creepgo4_1224 (A) + kova_stopsmooth_1228 (정1 C): even deceleration to
/// stop d_left ahead, blending into the direct one between GLIDE_BLEND_HIGH_M
/// and GLIDE_BLEND_LOW_M left.
pub fn glide_accel(d_left: f64, v_ego: f64) -> f64 {
    let v = if v_ego.is_finite() { v_ego.max(0.0) } else { 0.0 };
    let direct = v * v / (2.0 * d_left.max(GLIDE_LEFT_MIN_M));
    let keep = GLIDE_TAIL_SPEED * GLIDE_TAIL_SPEED / (2.0 * GLIDE_TAIL_DECEL);
    let mut a = direct;
    if v > GLIDE_TAIL_SPEED {
        let even = ((v * v - GLIDE_TAIL_SPEED * GLIDE_TAIL_SPEED)
            / (2.0 * (d_left - keep).max(0.05)))
        .min(2.0 * direct);
        let w = ((d_left - GLIDE_BLEND_LOW_M) / (GLIDE_BLEND_HIGH_M - GLIDE_BLEND_LOW_M))
            .clamp(0.0, 1.0);
        a = direct + w * (even - direct);
    }
    -(a.max(GLIDE_TAIL_MIN))
}

/// kova_startsoft_1228 (ⓒ): the distance to stand from v_ego on the end ramp
/// (from min(a_start, 0) down at END_JERK to END_ACCEL, then END_ACCEL).
pub fn creep_stop_m(v_ego: f64, a_start: f64) -> f64 {
    let v = if v_ego.is_finite() { v_ego.max(0.0) } else { 0.0 };
    let a = if a_start.is_finite() {
        a_start.min(0.0).max(END_ACCEL)
    } else {
        0.0
    };
    let t1 = (a - END_ACCEL) / END_JERK;
    let v1 = v + a * t1 - 0.5 * END_JERK * t1 * t1;
    if v1 <= 0.0 {
        let t = (a + (a * a + 2.0 * END_JERK * v).sqrt()) / END_JERK;
        v * t + 0.5 * a * t * t - END_JERK * t * t * t / 6.0
    } else {
        v * t1 + 0.5 * a * t1 * t1 - END_JERK * t1 * t1 * t1 / 6.0
            + v1 * v1 / (-2.0 * END_ACCEL)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LeadInput {
    pub present: bool,
    pub radar: bool,
    pub radar_track_id: i32,
    pub d_rel: f64,
    pub v_lead: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct CreepInputs {
    pub lead: LeadInput,
    /// `modelV2.leadsV3[0]` (None: no model lead).
    pub model_lead_prob: Option<f64>,
    pub model_lead_x0: Option<f64>,
    /// `modelV2.action.shouldStop`.
    pub model_should_stop: bool,
    pub buttons: bool,
    pub allowed: bool,
    pub standing: bool,
    pub v_ego: f64,
    /// `carState.aEgo`.
    pub a_ego: f64,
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
    roll_out_max: usize,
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
    roll_stopped_since: Option<i64>,
    roll_stopped_track: Option<i32>,
    roll_out: Vec<i64>,
    rolled: bool,
    release: bool,
    stood: bool,
    glide: bool,
    glide_still: i64,
    soft: bool,
    soft_since: Option<i64>,
    ramp: bool,
    ramp_cap: f64,
    over: bool,
    glide_taken: bool,
    taken_moving_since: Option<i64>,
    taken_travel: f64,
    taken_pos: Vec<(i64, f64)>,
    pub reason: &'static str,
}

impl StandCreep {
    pub fn new(enabled: bool, dt: f64) -> Self {
        let frames = (LEAD_STOPPED_NS as f64 / (dt * 1e9)).round();
        let roll_out_max = ((1.0 - ROLL_LEAD_STANDING_SHARE) * frames + 1e-6) as usize;
        let mut creep = Self {
            enabled,
            dt,
            roll_out_max,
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
            roll_stopped_since: None,
            roll_stopped_track: None,
            roll_out: Vec::new(),
            rolled: false,
            release: false,
            stood: true,
            glide: false,
            glide_still: 0,
            soft: false,
            soft_since: None,
            ramp: false,
            ramp_cap: 0.0,
            over: false,
            glide_taken: false,
            taken_moving_since: None,
            taken_travel: 0.0,
            taken_pos: Vec::new(),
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
        self.roll_stopped_since = None;
        self.roll_stopped_track = None;
        self.roll_out.clear();
        self.rolled = false;
        self.release = false;
        self.stood = true;
        self.glide = false;
        self.glide_still = 0;
        self.soft = false;
        self.soft_since = None;
        self.ramp = false;
        self.ramp_cap = 0.0;
        self.over = false;
        self.glide_taken = false;
        self.taken_moving_since = None;
        self.taken_travel = 0.0;
        self.taken_pos.clear();
        self.reason = "off";
    }

    fn lead_standing(&mut self, lead: LeadInput, now_ns: i64) -> bool {
        if !(lead.present
            && lead.radar
            && lead.v_lead.is_finite()
            && lead.v_lead.abs() < LEAD_STOPPED_SPEED)
        {
            self.lead_stopped_since = None;
            self.lead_stopped_track = None;
            return false;
        }
        if self.lead_stopped_track != Some(lead.radar_track_id)
            || self.lead_stopped_since.is_none()
        {
            self.lead_stopped_since = Some(now_ns);
            self.lead_stopped_track = Some(lead.radar_track_id);
        }
        now_ns - self.lead_stopped_since.unwrap_or(now_ns) >= LEAD_STOPPED_NS
    }

    fn lead_standing_rolled(&mut self, lead: LeadInput, a_ego: f64, now_ns: i64) -> bool {
        if !(lead.present && lead.radar) {
            self.roll_stopped_since = None;
            self.roll_stopped_track = None;
            self.roll_out.clear();
            return false;
        }
        let standing = roll_lead_standing(lead.v_lead, a_ego);
        if self.roll_stopped_since.is_some() && self.roll_stopped_track == Some(lead.radar_track_id)
        {
            self.roll_out.retain(|t| now_ns - *t < LEAD_STOPPED_NS);
            if !standing {
                self.roll_out.push(now_ns);
                if self.roll_out.len() > self.roll_out_max {
                    self.roll_stopped_since = None;
                    self.roll_stopped_track = None;
                    self.roll_out.clear();
                }
                return false;
            }
            return now_ns - self.roll_stopped_since.unwrap_or(now_ns) >= LEAD_STOPPED_NS;
        }
        self.roll_out.clear();
        if !standing {
            self.roll_stopped_since = None;
            self.roll_stopped_track = None;
            return false;
        }
        self.roll_stopped_since = Some(now_ns);
        self.roll_stopped_track = Some(lead.radar_track_id);
        now_ns - self.roll_stopped_since.unwrap_or(now_ns) >= LEAD_STOPPED_NS
    }

    fn rolling_in(i: &CreepInputs) -> bool {
        if !(i.lead.present
            && i.lead.radar
            && i.lead.d_rel.is_finite()
            && i.normal_stop_distance.is_finite()
            && i.lead.d_rel <= i.normal_stop_distance + ROLL_NEAR_M)
        {
            return false;
        }
        if i.a_prev.is_finite() && i.a_prev < 0.0 {
            return true;
        }
        i.model_should_stop
    }

    fn glide_start(
        &self,
        i: &CreepInputs,
        target: f64,
        standing_lead_rolled: bool,
        matches: bool,
    ) -> bool {
        if i.standing
            || !(CREEP_SPEED <= i.v_ego && i.v_ego < GLIDE_SPEED)
            || i.buttons
            || i.lead_go_state != LeadGoState::None
        {
            return false;
        }
        if !(i.lead.present
            && i.lead.radar
            && i.lead.d_rel.is_finite()
            && i.normal_stop_distance.is_finite()
            && standing_lead_rolled
            && matches)
        {
            return false;
        }
        let d = i.lead.d_rel;
        if !(target + GLIDE_START_MARGIN_M < d
            && d <= i.normal_stop_distance
                + ROLL_NEAR_M
                + i.v_ego * i.v_ego / (2.0 * GLIDE_FAR_DECEL))
        {
            return false;
        }
        if self.count >= MAX_PER_STOP {
            return false;
        }
        if i.restoring {
            let left = d - (target + GLIDE_AIM_M) - i.v_ego.max(0.0) * GLIDE_LOOKAHEAD_S;
            return i.a_prev.is_finite() && i.a_prev < 0.0 && glide_accel(left, i.v_ego) >= i.a_prev;
        }
        if i.a_prev.is_finite() && i.a_prev < 0.0 {
            return true;
        }
        i.model_should_stop
    }

    fn lead_moves(&mut self, lead: LeadInput, a_ego: f64, now_ns: i64) -> bool {
        let moving = if self.rolled {
            !roll_lead_standing(lead.v_lead, a_ego)
        } else {
            !(lead.v_lead.is_finite() && lead.v_lead.abs() < LEAD_STOPPED_SPEED)
        };
        if !(self.glide && self.glide_taken) {
            return moving;
        }
        if !moving {
            self.taken_moving_since = None;
            return false;
        }
        if self.taken_moving_since.is_none() {
            self.taken_moving_since = Some(now_ns);
        }
        now_ns - self.taken_moving_since.unwrap_or(now_ns) >= TAKEN_MOVE_NS
    }

    fn taken_d(&mut self, lead: LeadInput, v_ego: f64, now_ns: i64) -> f64 {
        self.taken_travel += v_ego.max(0.0) * self.dt;
        self.taken_pos.retain(|(t, _)| now_ns - *t < TAKEN_POS_NS);
        self.taken_pos.push((now_ns, self.taken_travel + lead.d_rel));
        let mean = self.taken_pos.iter().map(|(_, p)| *p).sum::<f64>() / self.taken_pos.len() as f64;
        (mean - self.taken_travel).min(lead.d_rel + TAKEN_POS_MAX_M)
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
            self.count = 0;
        }
        let lead = i.lead;
        let target = creep_target(i.personality);
        let standing_lead = self.lead_standing(lead, i.now_ns);
        let standing_lead_rolled = self.lead_standing_rolled(lead, i.a_ego, i.now_ns);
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
            self.glide_still = if self.glide && i.standing {
                self.glide_still + 1
            } else {
                0
            };
            if buttons {
                why = Some("button");
            } else if !(lead.present && lead.radar) {
                why = Some("radar lead gone");
            } else if !same {
                why = Some("another track");
            } else if self.lead_moves(lead, i.a_ego, i.now_ns) {
                why = Some("lead moves");
            } else if !matches {
                why = Some("model lead apart");
            } else if i.v_ego
                >= if self.glide {
                    GLIDE_SPEED
                } else if self.rolled {
                    CREEP_SPEED
                } else {
                    CREEP_SAFE_SPEED
                }
            {
                why = Some("speed");
            } else if !self.rolled
                && !self.over
                && i.v_ego >= CREEP_SPEED
                && (i.v_ego + i.a_ego.max(0.0) * CREEP_JUMP_LOOK_S >= CREEP_SAFE_SPEED
                    || lead.d_rel - target
                        < creep_stop_m(i.v_ego, i.a_prev)
                            + i.v_ego.max(0.0) * CREEP_LOOKAHEAD_S
                            + END_MARGIN_M)
            {
                why = Some("speed");
            } else if !self.rolled
                && self.over
                && i.v_ego >= CREEP_SPEED
                && lead.d_rel < target + creep_stop_m(i.v_ego, i.a_prev)
            {
                why = Some("stop distance");
            } else if i.lead_go_state != LeadGoState::None {
                why = Some("lead go");
            } else if i.restoring && !self.glide_taken {
                why = Some("restore");
            } else if if self.glide {
                (i.standing
                    && (i.v_ego.abs() < GLIDE_STOOD_SPEED
                        || self.glide_still as f64 * self.dt >= GLIDE_STOOD_S - 1e-9))
                    || lead.d_rel <= target
            } else {
                lead.d_rel <= target + END_MARGIN_M
            } {
                why = Some("reached");
            } else if self.moved && i.standing && !self.glide {
                why = Some("stood again");
            }
            if why.is_none() && self.glide {
                let d_glide = if self.glide_taken {
                    self.taken_d(lead, i.v_ego, i.now_ns)
                } else {
                    lead.d_rel
                };
                let left = d_glide
                    - (target + if self.glide_taken { TAKEN_AIM_M } else { GLIDE_AIM_M })
                    - i.v_ego.max(0.0) * GLIDE_LOOKAHEAD_S;
                let mut want = glide_accel(left, i.v_ego);
                let mut rise = self.cap + GLIDE_RELEASE_JERK * self.dt;
                if self.glide_taken {
                    want = want.min(
                        -(i.v_ego.max(0.0) * i.v_ego.max(0.0)
                            / (2.0 * left.max(GLIDE_LEFT_MIN_M)))
                        .max(TAKEN_TAIL_MIN),
                    );
                    if self.taken_moving_since.is_some() {
                        rise = self.cap;
                    }
                }
                self.cap = 0.0_f64.min(
                    (self.cap - END_JERK * self.dt).max(want.min(rise)),
                );
                self.reason = "gliding";
            } else if why.is_none() {
                self.moved = self.moved || i.v_ego >= 0.3;
                let left = lead.d_rel - (target + CREEP_AIM_M) - i.v_ego.max(0.0) * CREEP_LOOKAHEAD_S;
                let v_aim = CREEP_SPEED_AIM.min((2.0 * CREEP_DECEL * left.max(0.0)).sqrt());
                let want = (v_aim - i.v_ego) / CREEP_SPEED_TAU;
                if self.release {
                    self.cap = (END_ACCEL.min(self.cap)).max(
                        want.max(self.cap - END_JERK * self.dt)
                            .min(self.cap + CREEP_RELEASE_JERK * self.dt)
                            .min(0.0),
                    );
                    self.release = self.cap < 0.0;
                } else {
                    self.cap = CREEP_ACCEL.min(
                        END_ACCEL.max(
                            want.max(self.cap - END_JERK * self.dt)
                                .min(self.cap + CREEP_JERK * self.dt),
                        ),
                    );
                }
                if self.soft {
                    if i.v_ego > GO_SOFT_MOVE_SPEED {
                        self.soft = false;
                    } else {
                        if self.soft_since.is_none() && i.a_prev.is_finite() && i.a_prev > 0.0 {
                            self.soft_since = Some(i.now_ns);
                        }
                        if self
                            .soft_since
                            .is_some_and(|since| i.now_ns - since >= GO_SOFT_WAIT_NS)
                        {
                            self.soft = false;
                        }
                    }
                    if self.soft {
                        self.cap = self.cap.min(GO_SOFT_ACCEL);
                    }
                }
                self.reason = "creeping";
                if !self.rolled && i.v_ego >= CREEP_SPEED {
                    self.over = true;
                }
                if !self.rolled
                    && (self.ramp
                        || (i.v_ego >= CREEP_SPEED
                            && lead.d_rel
                                <= target + CREEP_AIM_M + creep_stop_m(i.v_ego, i.a_prev)))
                {
                    self.ramp_cap = END_ACCEL.max(
                        (if self.ramp {
                            self.ramp_cap
                        } else {
                            i.a_prev.min(0.0)
                        }) - END_JERK * self.dt,
                    );
                    self.ramp = true;
                    self.cap = self.cap.min(self.ramp_cap);
                    self.reason = "creep ramp";
                }
            } else {
                self.active = false;
                self.reason = match why.unwrap_or("end") {
                    "button" => "end: button",
                    "radar lead gone" => "end: radar lead gone",
                    "another track" => "end: another track",
                    "lead moves" => "end: lead moves",
                    "model lead apart" => "end: model lead apart",
                    "speed" => "end: speed",
                    "stop distance" => "end: stop distance",
                    "lead go" => "end: lead go",
                    "restore" => "end: restore",
                    "reached" => "end: reached",
                    "stood again" => "end: stood again",
                    _ => "end",
                };
                if buttons {
                    self.ending = false;
                } else if !i.standing {
                    self.ending = true;
                    self.end_accel = i.a_prev.min(0.0);
                }
                if self.glide && i.standing && why == Some("reached") && lead.present && lead.radar
                {
                    self.in_stop = true;
                    self.travel = 0.0;
                    self.back_since = None;
                    self.stood = false;
                    self.held_track = Some(lead.radar_track_id);
                    self.held_d = Some(lead.d_rel);
                    self.held_lost_since = None;
                }
                self.glide = false;
                self.glide_taken = false;
                self.taken_moving_since = None;
                self.taken_travel = 0.0;
                self.taken_pos.clear();
            }
        } else if self.ending {
            if i.standing {
                self.ending = false;
            } else {
                self.end_accel = END_ACCEL.max(self.end_accel - END_JERK * self.dt);
            }
        }
        if !self.active
            && !self.ending
            && self.glide_start(&i, target, standing_lead_rolled, matches)
        {
            self.active = true;
            self.moved = true;
            self.rolled = true;
            self.glide = true;
            self.release = false;
            self.cap = if i.a_prev.is_finite() {
                i.a_prev.min(0.0)
            } else {
                0.0
            };
            self.track = Some(lead.radar_track_id);
            self.target = Some(target);
            self.count += 1;
            self.glide_taken = i.restoring;
            self.taken_moving_since = None;
            self.taken_travel = 0.0;
            self.taken_pos.clear();
            self.reason = "start gliding";
        }
        if !self.active && !self.ending {
            let mut why: Option<&'static str> = None;
            let rolling = !i.standing && Self::rolling_in(&i);
            if !i.standing && !rolling {
                why = Some("not standing");
            } else if buttons {
                why = Some("button");
            } else if i.v_ego >= CREEP_SPEED {
                why = Some("speed");
            } else if i.lead_go_state != LeadGoState::None {
                why = Some("lead go");
            } else if !(lead.present && lead.radar) {
                why = Some("no radar lead");
            } else if !(if rolling {
                standing_lead_rolled
            } else {
                standing_lead
            }) {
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
                self.soft = !rolling;
                self.soft_since = None;
                self.rolled = rolling;
                if rolling && i.a_prev.is_finite() {
                    self.cap = i.a_prev.min(CREEP_ACCEL);
                }
                self.release = rolling && self.cap < 0.0;
                self.track = Some(lead.radar_track_id);
                self.target = Some(target);
                self.ramp = false;
                self.ramp_cap = 0.0;
                self.over = false;
                self.count += 1;
                first_start = !self.in_stop || self.back_since.is_some();
                if first_start {
                    self.in_stop = true;
                    self.travel = 0.0;
                    self.back_since = None;
                    self.stood = !rolling;
                }
                self.held_track = Some(lead.radar_track_id);
                self.held_d = Some(lead.d_rel);
                self.held_lost_since = None;
                self.reason = if rolling { "start rolling" } else { "start" };
            } else if !self.reason.starts_with("end") {
                self.reason = why.unwrap_or(self.reason);
            }
        }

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
            let own = (self.active || self.ending) && !self.rolled && self.over;
            if i.v_ego >= if own { CREEP_SAFE_SPEED } else { CREEP_SPEED }
                && self.back_since.is_none()
            {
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
                let stood_now = !self.stood && i.standing;
                if stood_now {
                    self.stood = true;
                    self.travel = 0.0;
                }
                if self.stood {
                    self.travel += i.v_ego.max(0.0) * self.dt;
                }
                self.stop_distance = Some(
                    target + (i.normal_stop_distance - target) * back,
                );
                let crept_stop =
                    self.back_since.is_none() && !first_start && self.stood && !stood_now;
                self.creep_travel_m = if crept_stop { Some(self.travel) } else { None };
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
            model_should_stop: false,
            buttons: false,
            allowed: true,
            standing: true,
            v_ego: 0.0,
            a_ego: 0.0,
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
        creep.update(inputs(l, now));
        assert!(!creep.active);
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active, "{}", creep.reason);
        assert_eq!(creep.track, Some(42));
        assert_eq!(creep.target, Some(2.5));
        assert_eq!(creep.count, 1);
        // kova_startsoft_1228 ⓐ: standing, at most GO_SOFT_ACCEL (0.15).
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(creep.cap > 0.0 && creep.cap <= GO_SOFT_ACCEL + 1e-9, "{}", creep.cap);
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
        i.now_ns += 50_000_000;
        creep.update(i);
        assert!((creep.end_accel - (-0.05)).abs() < 1e-9, "{}", creep.end_accel);
        assert!(!creep.active && creep.ending);
    }

    #[test]
    fn soft_start_rises_to_the_go_cap_once_the_wheels_roll() {
        let mut creep = StandCreep::new(true, 0.05);
        let l = lead(6.0, 0.0, 42);
        let mut now = 0_i64;
        creep.update(inputs(l, now));
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active);
        // Standing: the soft cap holds at 0.15.
        for _ in 0..10 {
            now += 50_000_000;
            creep.update(inputs(l, now));
            assert!(creep.cap <= GO_SOFT_ACCEL + 1e-9);
        }
        // Rolling over 0.3 km/h: soft ends and the cap rises to +0.3.
        for _ in 0..30 {
            now += 50_000_000;
            let mut i = inputs(lead(6.0, 0.0, 42), now);
            i.standing = false;
            i.v_ego = 0.5;
            creep.update(i);
            if !creep.active {
                break;
            }
        }
        assert!(!creep.active || creep.cap > GO_SOFT_ACCEL);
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
        now += 50_000_000;
        let mut i = inputs(lead(5.5, 0.0, 42), now);
        i.standing = false;
        i.v_ego = 0.2;
        creep.update(i);
        assert!(creep.active, "{}", creep.reason);
        assert!(creep.travel > 0.0 && creep.travel <= 0.2 * 0.05 + 1e-9, "{}", creep.travel);
        assert_eq!(creep.stop_distance, Some(2.5));
        assert!(creep.creep_travel_m.is_some());
    }

    #[test]
    fn at_most_two_creeps_per_stop() {
        let mut creep = StandCreep::new(true, 0.05);
        let l = lead(6.0, 0.0, 42);
        let mut now = 0_i64;
        creep.update(inputs(l, now));
        now += 500_000_001;
        creep.update(inputs(l, now));
        assert!(creep.active);
        assert_eq!(creep.count, 1);
        now += 50_000_000;
        let mut stop = inputs(l, now);
        stop.buttons = true;
        creep.update(stop);
        assert!(!creep.active && !creep.ending);
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(creep.active);
        assert_eq!(creep.count, 2);
        now += 50_000_000;
        let mut stop = inputs(l, now);
        stop.buttons = true;
        creep.update(stop);
        now += 50_000_000;
        creep.update(inputs(l, now));
        assert!(!creep.active);
        assert_eq!(creep.count, 2);
        now += 50_000_000;
        let mut moving = inputs(l, now);
        moving.standing = false;
        moving.v_ego = 1.5;
        creep.update(moving);
        assert_eq!(creep.count, 0);
    }

    fn expected_glide(d: f64, v: f64) -> f64 {
        let direct = v * v / (2.0 * d.max(GLIDE_LEFT_MIN_M));
        let keep = GLIDE_TAIL_SPEED * GLIDE_TAIL_SPEED / (2.0 * GLIDE_TAIL_DECEL);
        let even = ((v * v - GLIDE_TAIL_SPEED * GLIDE_TAIL_SPEED)
            / (2.0 * (d - keep).max(0.05)))
        .min(2.0 * direct);
        let w = ((d - GLIDE_BLEND_LOW_M) / (GLIDE_BLEND_HIGH_M - GLIDE_BLEND_LOW_M)).clamp(0.0, 1.0);
        -( (direct + w * (even - direct)).max(GLIDE_TAIL_MIN) )
    }

    #[test]
    fn glide_blends_the_even_deceleration_into_the_direct_one() {
        let v = 1.0;
        // At GLIDE_BLEND_LOW_M the direct deceleration, at GLIDE_BLEND_HIGH_M
        // the even one (capped at twice the direct), and a straight blend in
        // between.
        for d in [GLIDE_BLEND_LOW_M, 0.5, GLIDE_BLEND_HIGH_M, 1.0] {
            assert!((glide_accel(d, v) - expected_glide(d, v)).abs() < 1e-9, "{d}");
        }
        assert!(glide_accel(GLIDE_BLEND_HIGH_M, v) > glide_accel(GLIDE_BLEND_LOW_M, v));
        // At and under GLIDE_TAIL_SPEED it is the direct one.
        let tail = glide_accel(0.2, GLIDE_TAIL_SPEED);
        assert!((tail - (-(GLIDE_TAIL_SPEED * GLIDE_TAIL_SPEED / (2.0 * 0.2)).max(GLIDE_TAIL_MIN)))
            .abs() < 1e-9);
    }

    #[test]
    fn creep_stop_distance_is_the_end_ramp_distance() {
        // From 4 km/h on the end ramp: about 1.65 m (comment arithmetic).
        let d = creep_stop_m(4.0 / 3.6, 0.0);
        assert!(d > 1.4 && d < 1.9, "{d}");
        // From 6 km/h: about 3.19 m.
        let d6 = creep_stop_m(6.0 / 3.6, 0.0);
        assert!(d6 > 3.0 && d6 < 3.4, "{d6}");
        assert_eq!(creep_stop_m(0.0, 0.0), 0.0);
    }

    #[test]
    fn a_glide_starts_while_rolling_in_and_stops_at_the_target() {
        let mut creep = StandCreep::new(true, 0.05);
        let mut now = 0_i64;
        // Lead standing as for rolling in (v - 0.25 * min(a,0) under 0.25):
        // 1.0 m/s at aEgo -1.0 gives 1.25 → not standing; use 0.2 m/s with
        // aEgo -1.0 → 0.45 → not standing; lead 0.0 → standing.
        let l = lead(6.0, 0.0, 7);
        let mut i = inputs(l, now);
        i.standing = false;
        i.v_ego = 10.0 / 3.6; // 10 km/h: glide range
        i.a_prev = -0.8;
        i.a_ego = -0.8;
        i.model_should_stop = true;
        // Lead standing 0.5 s (rolled timer), rolling in near the stop.
        for _ in 0..12 {
            creep.update(i);
            if creep.active {
                break;
            }
            i.now_ns += 50_000_000;
        }
        assert!(creep.active && creep.glide, "{}", creep.reason);
        assert_eq!(creep.reason, "start gliding");
        // While gliding it lowers at most END_JERK and never goes over 0.
        let before = creep.cap;
        i.now_ns += 50_000_000;
        i.v_ego = 9.0 / 3.6;
        i.lead.d_rel = 4.5;
        i.model_lead_x0 = Some(4.5 + RADAR_TO_CAMERA);
        creep.update(i);
        assert!(creep.cap <= 0.0 && creep.cap >= before - END_JERK * 0.05 - 1e-9);
    }

    #[test]
    fn restore_takeover_and_lead_move_wait() {
        let mut creep = StandCreep::new(true, 0.05);
        let mut now = 0_i64;
        let mut i = inputs(lead(8.0, 0.0, 9), now);
        i.standing = false;
        i.v_ego = 8.0 / 3.6;
        i.a_prev = -0.9;
        i.a_ego = -0.9;
        i.model_should_stop = true;
        i.restoring = true;
        for _ in 0..12 {
            creep.update(i);
            if creep.active {
                break;
            }
            i.now_ns += 50_000_000;
        }
        assert!(creep.active && creep.glide && creep.glide_taken, "{}", creep.reason);
        // Lead moves: a taken-over glide ends only after TAKEN_MOVE_NS out of
        // the standing band.
        i.now_ns += 50_000_000;
        i.lead.v_lead = 0.8;
        i.a_ego = 0.0;
        i.restoring = false;
        i.lead.d_rel = 6.0;
        i.model_lead_x0 = Some(6.0 + RADAR_TO_CAMERA);
        creep.update(i);
        assert!(creep.active, "{}", creep.reason);
        i.now_ns += 500_000_000;
        creep.update(i);
        assert!(!creep.active, "{}", creep.reason);
        assert_eq!(creep.reason, "end: lead moves");
    }
}
