//! Kova longitudinal adapter for plannerd (Param `ControlMode` = 2).
//!
//! `ControlMode` is re-read while the car is stopped with the cruise off, so a
//! choice in the 당근웹 도구 page applies without a restart then (while
//! engaged or moving it waits for the next stopped, cruise-off frame; `sync_mode`).
//! In Kova mode the planner keeps its ACADOS MPC,
//! lead handling, stop-line signals and carrot cruise/navigation, and adds the
//! KovaPilot pieces, each with its own 당근웹 도구 switch read at the same
//! start (every piece is gated on Kova mode: in Rust mode this adapter does
//! not exist, so nothing here touches the normal carrot controller):
//!   * `KovaCurveSlowdown`: a vision curve speed cap from the model path caps
//!     the cruise speed the MPC aims for (`openpilot_kova_control::curve`), plus
//!     the curve cap candidate of `get_cruise_accel` (min only) whose
//!     deceleration floor drops from the cruise -0.5 m/s² to -1.2 m/s² in a
//!     bend over 0.9 of the steering limit (`curve_steer_decel`);
//!   * `KovaApproachSlowdown`: early approach to a slower lead (`approach`)
//!     lowers the target acceleration after the plan is made (min only);
//!   * `KovaLaunchProfile`: stood-still launch and turn profile (`launch`) plus
//!     the driving personality's acceleration limit (`personality`). The
//!     launch gets the lead departure evidence and the lead-go candidate split
//!     (`lead_restart`, `launch::LeadGoInputs`): standing, the e2e model says
//!     stop but the radar lead has left and the model path 10 s ahead goes,
//!     so the launch follows the lead off without the model candidate;
//!   * free-road raise (`free_accel`): with no lead, no cap and the model
//!     plan only holding its speed, the plan's acceleration is lifted towards
//!     the set speed after 3 s at the personality's raise acceleration;
//!   * follow boost (`follow_boost`): while a radar lead pulls away beyond the
//!     gap level's following distance the plan's acceleration gets a small
//!     bias and share of itself (raise only, bounded by the set speed);
//!   * the driving personality's acceleration ceiling on the cruise plan.
//! Every piece except the free-road/follow raise only ever lowers the plan; the
//! MPC's own deceleration, the stop-line and the signal holds win as they are.
//! The curve cap is still the MPC's cruise target; `curve_steer_decel` uses
//! roll 0 (plannerd's longitudinal input carries no live roll). The remaining
//! 12/22–24 KovaPilot pieces (`stand_creep`, the launch go cap) stay in the
//! crate with their tests: this adapter has no MPC stop-distance input or
//! CAN-FD gate for them. The early approach takes the frame's stop distance
//! (`stop_dist`, 6 m default).

use crate::carrot::CarrotPlanner;
use crate::longitudinal_planner::{Input, LongitudinalPlanner};
use crate::parameters::Parameters;
use crate::types::{MpcSource, Personality, PlannerMode};
use crate::Error;
use openpilot_control_policy::math::interp;
use openpilot_kova_control::approach::{Approach, Lead as ApproachLead};
use openpilot_kova_control::curve::{estimate_curve, CurveLimiter, CurveLimits};
use openpilot_kova_control::curve_steer_decel::{curve_over_steer_limit, CURVE_STEER_DECEL_MPS2};
use openpilot_kova_control::follow_boost::{FollowBoost, Lead as BoostLead};
use openpilot_kova_control::free_accel::{hold_reasons, FreeRoadRaise, Reasons};
use openpilot_kova_control::launch::{LaunchInputs, LaunchProfile, LeadGoInputs, ACCEL_MAX};
use openpilot_kova_control::lead_restart::LeadObservation;
use openpilot_kova_control::personality::{
    cruise_accel_limits, follow_boost_values, raise_accel, Personality as KovaPersonality,
};

/// Planner tick (s), the same `dt` the runtime loads the planner with.
const PLANNER_DT: f64 = 0.05;
/// Kova `get_cruise_accel` cruise jerk limits: breakpoints (m/s) and values
/// (m/s³).
const J_CRUISE_BP: [f64; 4] = [0., 10., 25., 40.];
const J_CRUISE_VALS: [f64; 4] = [1.6, 1.2, 0.8, 0.6];
/// `A_CRUISE_MIN`: the cruise candidate's deceleration floor (m/s²).
const A_CRUISE_MIN: f64 = -0.5;
/// `follow_boost.STOP_DISTANCE` (no gap scale in this planner).
const STOP_DISTANCE_M: f64 = 6.0;
/// `launch_runtime._observation` limits for the lead departing evidence.
const LAUNCH_LEAD_MAX_DISTANCE_M: f64 = 20.0;
const LAUNCH_LEAD_MAX_LATERAL_M: f64 = 1.0;
const LAUNCH_LEAD_MIN_PROB: f64 = 0.5;

/// Param of the curve slowdown switch (default on).
pub const CURVE_SWITCH: &str = "KovaCurveSlowdown";
/// Param of the early approach switch (default on).
pub const APPROACH_SWITCH: &str = "KovaApproachSlowdown";
/// Param of the launch / turn profile switch (default on).
pub const LAUNCH_SWITCH: &str = "KovaLaunchProfile";

pub fn kova_personality(p: Personality) -> KovaPersonality {
    match p {
        Personality::Aggressive => KovaPersonality::Aggressive,
        Personality::Standard => KovaPersonality::Standard,
        Personality::Relaxed => KovaPersonality::Relaxed,
        Personality::MoreRelaxed => KovaPersonality::MoreRelaxed,
    }
}

/// The three 당근웹 도구 switches of this half, all on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub curve: bool,
    pub approach: bool,
    pub launch: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            curve: true,
            approach: true,
            launch: true,
        }
    }
}

impl Switches {
    /// Read once at start, like `ControlMode`. A missing or unreadable key is
    /// on (the web shows the default 1).
    pub fn read(params: &mut impl Parameters) -> Result<Self, Error> {
        Ok(Self {
            curve: params.boolean_or(CURVE_SWITCH, true)?,
            approach: params.boolean_or(APPROACH_SWITCH, true)?,
            launch: params.boolean_or(LAUNCH_SWITCH, true)?,
        })
    }
}

pub struct Kova {
    curve: CurveLimiter,
    launch: LaunchProfile,
    approach: Approach,
    personality: KovaPersonality,
    /// The target acceleration given last frame (launch rise base).
    previous_accel: f64,
    switches: Switches,
    /// Free-road raise (raise the plan towards the set speed on an open road).
    free_raise: FreeRoadRaise,
    /// Follow boost (small bias while a radar lead pulls away beyond the gap).
    follow_boost: FollowBoost,
    /// Acceleration of the curve cap candidate last frame (`get_cruise_accel`).
    a_speed_cap: Option<f64>,
    /// The followed curve cap is in a bend over 0.9 of the steering limit
    /// (kova_curvefix_1223); kept while the curve cap stays.
    curve_steer_decel: bool,
}

impl Default for Kova {
    fn default() -> Self {
        Self::new(Switches::default())
    }
}

impl Kova {
    pub fn new(switches: Switches) -> Self {
        let personality = KovaPersonality::Standard;
        Self {
            curve: CurveLimiter::new(0.8),
            launch: LaunchProfile::for_personality(personality),
            approach: Approach::default(),
            personality,
            previous_accel: 0.,
            switches,
            free_raise: FreeRoadRaise::new(PLANNER_DT),
            follow_boost: FollowBoost::new(PLANNER_DT),
            a_speed_cap: None,
            curve_steer_decel: false,
        }
    }

    pub fn switches(&self) -> Switches {
        self.switches
    }

    pub fn set_personality(&mut self, p: KovaPersonality) {
        if p != self.personality {
            self.personality = p;
            self.launch
                .set_reaction(openpilot_kova_control::personality::launch_profile(p));
        }
    }

    /// The curve cap in force (None: no bend ahead or the switch is off).
    pub fn curve_cap(&self) -> Option<f64> {
        self.curve.cap()
    }

    /// The cruise target after the driving personality's acceleration
    /// *ceiling* only. The personality's lower bound is deliberately not
    /// applied: it would raise (weaken) the MPC's own cruise or navigation
    /// deceleration, e.g. Standard's -0.5 m/s² floor turning a -2.0 m/s²
    /// cruise deceleration into -0.5.
    pub fn personality_target(&self, speed: f64, target: f64) -> f64 {
        let (_a_min, a_max) = cruise_accel_limits(self.personality, speed);
        target.min(a_max)
    }

    /// Drops the curve cap and its recovery on a long-control reset, so the
    /// bend from before the reset does not keep capping the resumed cruise.
    pub fn reset_curve(&mut self) {
        self.curve.reset();
        self.curve_steer_decel = false;
        self.a_speed_cap = None;
    }

    /// Curve slowdown: the cruise speed the MPC aims for, capped by the vision
    /// curve limiter. `cruise` and the result are m/s. With the switch off the
    /// cruise is returned untouched and no state is kept.
    pub fn cap_cruise(&mut self, input: &Input<'_>, cruise: f64) -> f64 {
        if !self.switches.curve {
            self.reset_curve();
            return cruise;
        }
        let car = input.carrot.car;
        let model = input.carrot.model;
        let estimate = estimate_curve(
            &model.position.t,
            &model.position.x,
            &model.position.y,
            &model.velocity.x,
            &model.orientation_rate.z,
            car.v_ego,
            car.a_ego,
            cruise,
            &CurveLimits::default(),
        );
        let now_ns = i64::try_from(input.boot_ns).unwrap_or(i64::MAX);
        match self.curve.update(now_ns, &estimate, cruise) {
            Some(cap) => {
                // kova_curvefix_1223: the followed curve cap is in a bend the
                // car would take over 0.9 of the steering limit at this speed
                // (kept while the cap stays; roll is taken as 0 here).
                let over = curve_over_steer_limit(
                    &model.position.t,
                    &model.position.x,
                    &model.position.y,
                    &model.velocity.x,
                    &model.orientation_rate.z,
                    car.v_ego,
                    0.,
                );
                self.curve_steer_decel = self.curve_steer_decel || over;
                cruise.min(cap)
            }
            None => {
                self.curve_steer_decel = false;
                self.a_speed_cap = None;
                cruise
            }
        }
    }

    /// Whether the followed curve cap is in a bend over the steering limit
    /// (`curve_steer_decel.rs`, kova_curvefix_1223).
    pub fn curve_steer_decel(&self) -> bool {
        self.curve_steer_decel
    }

    /// KovaPilot's curve cap candidate (`get_cruise_accel`): the acceleration
    /// that follows the curve cap, clipped to [-0.5, 2.0] m/s² and to the
    /// cruise jerk limits. In a bend over the steering limit
    /// (`curve_steer_decel`) the deceleration floor drops to -1.2 m/s²
    /// (CURVE_STEER_DECEL_MPS2, the camera's), so the car gets down to the cap
    /// in time. Returns the candidate acceleration (to be taken as a min only),
    /// or None with the switch off, no curve cap, or an unusable input.
    pub fn curve_cap_accel(&mut self, input: &Input<'_>, base_accel: f64, dt: f64) -> Option<f64> {
        let cap = if self.switches.curve {
            self.curve.cap()
        } else {
            None
        }?;
        let v_ego = input.carrot.car.v_ego;
        if !(cap.is_finite() && v_ego.is_finite() && base_accel.is_finite() && dt > 0.) {
            self.a_speed_cap = None;
            return None;
        }
        let a_min = if self.curve_steer_decel {
            -CURVE_STEER_DECEL_MPS2
        } else {
            A_CRUISE_MIN
        };
        let target = (cap - v_ego).clamp(a_min, ACCEL_MAX);
        let jerk = interp(v_ego, &J_CRUISE_BP, &J_CRUISE_VALS).ok()?;
        let prev = self.a_speed_cap.unwrap_or(base_accel);
        let lower = (prev.min(base_accel) - jerk * dt).min(prev + jerk * dt);
        let upper = prev + jerk * dt;
        let a_cap = target.clamp(lower, upper);
        self.a_speed_cap = Some(a_cap);
        Some(a_cap)
    }

    /// The turn path curvature: the car's current curvature
    /// (`controlsState.curvature`, what the wheel is turning now). KovaPilot
    /// also takes the model's desired curvature; plannerd's model message does
    /// not carry it here, so the wheel curvature alone is used.
    fn turn_curvature(input: &Input<'_>) -> f64 {
        if input.curvature.is_finite() {
            input.curvature.abs()
        } else {
            0.
        }
    }

    fn allowed(input: &Input<'_>, reset: bool) -> bool {
        let car = input.carrot.car;
        !reset
            && input.enabled
            && input.long_active_checks
            && !input.force_deceleration
            && !car.gas_pressed
            && !car.brake_pressed
    }

    /// Early approach to a slower lead (`get_approach_decel`): the braking
    /// candidate (negative m/s²), or None with the switch off or not allowed.
    pub fn approach_decel(
        &mut self,
        input: &Input<'_>,
        enabled: bool,
        a_others: f64,
        dt: f64,
    ) -> Option<f64> {
        if !self.switches.approach {
            return None;
        }
        let car = input.carrot.car;
        let radar = input.carrot.radar;
        let leads = [
            ApproachLead {
                present: radar.lead_one.status,
                d_rel: radar.lead_one.d_rel,
                v_lead: radar.lead_one.v_lead,
            },
            ApproachLead {
                present: radar.lead_two.status,
                d_rel: radar.lead_two.d_rel,
                v_lead: radar.lead_two.v_lead,
            },
        ];
        let personality = kova_personality(input.carrot.personality);
        self.approach.update(
            leads,
            car.v_ego,
            t_follow(personality),
            self.previous_accel,
            enabled,
            a_others,
            dt,
        )
    }

    /// The lead the departure evidence sees (`launch_runtime._observation`):
    /// a radar track nearer than 20 m, within 1 m sideways, model prob ≥ 0.5.
    fn lead_observation(input: &Input<'_>) -> Option<LeadObservation> {
        let lead = input.carrot.radar.lead_one;
        if !lead.status
            || !lead.radar
            || lead.radar_track_id < 0
            || ![lead.d_rel, lead.y_rel, lead.v_lead, lead.model_prob]
                .iter()
                .all(|v| v.is_finite())
            || !(lead.d_rel > 0. && lead.d_rel <= LAUNCH_LEAD_MAX_DISTANCE_M)
            || lead.y_rel.abs() > LAUNCH_LEAD_MAX_LATERAL_M
            || lead.model_prob < LAUNCH_LEAD_MIN_PROB
        {
            return None;
        }
        Some(LeadObservation {
            track_id: i64::from(lead.radar_track_id),
            distance_m: lead.d_rel,
            speed_mps: lead.v_lead,
            sample_ns: i64::try_from(input.carrot.radar_ns).unwrap_or(i64::MAX),
        })
    }

    /// Launch from a standstill and leaving a turn by driving personality: the
    /// (target acceleration, stop request) to apply, or None with the switch
    /// off (the plan stays the MPC's). Gets the radar lead observation for the
    /// departure evidence (`lead_restart`) and the candidate split
    /// (`LeadGoInputs`): the e2e model candidate is `modelV2.action`, the rest
    /// is this planner's MPC plan handed in as `target_accel`/`should_stop`.
    pub fn launch_limit(
        &mut self,
        input: &Input<'_>,
        allowed: bool,
        target_accel: f64,
        should_stop: bool,
        dt: f64,
    ) -> Option<(f64, bool)> {
        if !self.switches.launch {
            return None;
        }
        let car = input.carrot.car;
        let model = input.carrot.model;
        let speed = car.v_ego;
        let now_ns = i64::try_from(input.boot_ns).unwrap_or(i64::MAX);
        let curvature = if allowed {
            Self::turn_curvature(input)
        } else {
            0.
        };
        let standing = car.standstill && speed.abs() < 0.1;
        let lat_accel = speed * speed * curvature;
        let lead = Self::lead_observation(input);
        // `modelV2.velocity.x[-1]`, 10 s ahead (NaN unless the whole 33-point
        // path is there, as kova `model_end_speed`).
        let model_end_speed = if model.velocity.x.len() == 33 {
            model
                .velocity
                .x
                .last()
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(f64::NAN)
        } else {
            f64::NAN
        };
        let lead_go = LeadGoInputs {
            model_accel: model.action.desired_acceleration,
            model_should_stop: model.action.should_stop,
            others_accel: target_accel,
            others_should_stop: should_stop,
            model_end_speed,
            alert_lead: lead,
        };
        let inputs = LaunchInputs {
            lead,
            allowed,
            standing,
            v_ego: speed,
            should_stop,
            target_accel,
            previous_accel: self.previous_accel,
            now_ns,
            dt,
            lat_accel,
            curvature,
            lead_go: Some(lead_go),
            pitch: f64::NAN,
            rolling_backward: false,
            creep_travel_m: None,
        };
        let (out, stop) = self.launch.constrain_inputs(inputs);
        if out.is_finite() {
            self.previous_accel = out;
        }
        Some((out, stop))
    }

    /// KovaPilot's free-road raise (`free_accel.rs`) and follow boost
    /// (`follow_boost.rs`): the plan's acceleration is lifted towards the set
    /// speed on an open road after 3 s (`raise_accel` of the personality), and
    /// gets a small bias and share while a radar lead pulls away beyond the
    /// gap level's following distance. Returns Some(raised) only when the
    /// candidate is above `base_accel` (a raise only; never lowers), bounded
    /// so a frame cannot pass the set speed. `allowed` is the engagement gate;
    /// any hold reason resets the raise at once.
    #[allow(clippy::too_many_arguments)]
    pub fn raise_accel(
        &mut self,
        input: &Input<'_>,
        cruise: f64,
        base_accel: f64,
        should_stop: bool,
        allowed: bool,
        lane_change_active: bool,
    ) -> Option<f64> {
        let car = input.carrot.car;
        let model = input.carrot.model;
        let radar = input.carrot.radar;
        let speed = car.v_ego;
        let personality = kova_personality(input.carrot.personality);
        let capped = self.curve.cap().is_some() || lane_change_active;
        let reasons = hold_reasons(&Reasons {
            a_e2e: base_accel,
            should_stop_e2e: should_stop,
            plan_times: &model.velocity.t,
            plan_speeds: &model.velocity.x,
            lead_present: radar.lead_one.status,
            lead_two_present: radar.lead_two.status,
            capped,
            // No navigation turn distance is wired into the longitudinal input.
            turn_ahead_m: None,
            v_ego: speed,
            standstill: car.standstill,
        });
        let a_raised = self.free_raise.update(
            allowed,
            reasons,
            base_accel,
            speed,
            cruise,
            raise_accel(personality),
        );
        let lead = BoostLead {
            present: radar.lead_one.status,
            radar: radar.lead_one.radar,
            d_rel: radar.lead_one.d_rel,
            v_lead: radar.lead_one.v_lead,
            a_lead_k: radar.lead_one.a_lead_k,
            model_prob: radar.lead_one.model_prob,
        };
        let a_boosted = self.follow_boost.update_scaled(
            allowed,
            Some(&lead),
            speed,
            a_raised,
            should_stop,
            capped,
            personality,
            follow_boost_values(personality),
            1.0,
            STOP_DISTANCE_M,
        );
        if !(a_boosted.is_finite() && a_boosted > base_accel && cruise.is_finite()) {
            return None;
        }
        // The set speed is the ceiling: one frame may not pass it.
        let ceiling = cruise - speed;
        if ceiling <= 0. {
            return None;
        }
        Some(a_boosted.min(ceiling))
    }

    /// Applies the persona limit, curve cap candidate, early approach, the
    /// free-road/follow raise and the launch/turn limits to the plan the MPC
    /// made. The raise only lifts towards the set speed; every other piece
    /// only lowers the target. The caller applies the stop-line and signal
    /// constraints afterwards.
    pub fn apply(
        &mut self,
        planner: &mut LongitudinalPlanner,
        input: &Input<'_>,
        carrot: &CarrotPlanner,
        cruise: f64,
        reset: bool,
    ) {
        let car = input.carrot.car;
        let speed = car.v_ego;
        let personality = kova_personality(input.carrot.personality);
        self.set_personality(personality);
        let dt = planner.dt();

        // Driving personality: the cruise candidate's acceleration *ceiling*
        // only (kova_personaccel_1204). The personality's lower bound is never
        // applied to the MPC's own deceleration: a floor such as Standard's
        // -0.5 m/s² must not weaken a -2.0 m/s² cruise or navigation
        // deceleration. The switch is the launch/profile one, as the 당근웹
        // row says (성향별 출발·가속 한도 포함).
        if self.switches.launch
            && planner.mpc.mode == PlannerMode::Acc
            && matches!(planner.mpc.source, MpcSource::Cruise)
            && !reset
            && !input.force_deceleration
            && speed.is_finite()
        {
            let before = planner.target_acceleration;
            let a_max = self.personality_target(speed, before);
            if a_max < before {
                planner.target_acceleration = a_max;
                planner.desired_acceleration = planner.desired_acceleration.min(a_max);
                planner.target_speed = planner.target_speed.min((speed + a_max * dt).max(0.));
            }
        }

        // Curve cap candidate (`get_cruise_accel`): follows the curve cap
        // down to -0.5 m/s² (-1.2 m/s² in a bend over the steering limit,
        // curve_steer_decel.rs). Min only.
        let before = planner.target_acceleration;
        if let Some(a_cap) = self.curve_cap_accel(input, before, dt) {
            if a_cap < planner.target_acceleration {
                let out = a_cap;
                planner.desired_acceleration = planner.desired_acceleration.min(out);
                planner.target_speed = planner.target_speed.min((speed + out * dt).max(0.));
                planner.target_acceleration = out;
            }
        }

        // Early approach to a slower lead: one more braking candidate in the
        // minimum.
        let approach_enabled = Self::allowed(input, reset) && !planner.should_stop;
        let a_others = if planner.target_acceleration.is_finite() {
            planner.target_acceleration
        } else {
            0.
        };
        if let Some(a_approach) = self.approach_decel(input, approach_enabled, a_others, dt) {
            if a_approach < planner.target_acceleration {
                let out = a_approach;
                planner.desired_acceleration = planner.desired_acceleration.min(out);
                planner.target_speed = planner.target_speed.min((speed + out * dt).max(0.));
                planner.target_acceleration = out;
            }
        }

        // Free-road raise and follow boost: lift the plan's acceleration towards
        // the set speed on an open road (raise only, bounded by the set speed).
        // Runs before the launch limit so the launch/turn profile still caps it.
        if planner.mpc.mode == PlannerMode::Acc && !reset {
            let before = planner.target_acceleration;
            if let Some(raised) = self.raise_accel(
                input,
                cruise,
                before,
                planner.should_stop,
                Self::allowed(input, reset),
                carrot.lane_change_active,
            ) {
                if raised > before && raised.is_finite() {
                    planner.target_acceleration = raised;
                    planner.desired_acceleration = planner.desired_acceleration.max(raised);
                    let next_speed = (speed + raised * dt).min(cruise).max(0.);
                    planner.target_speed = planner.target_speed.max(next_speed);
                }
            }
        } else {
            // Blended/reset frames hold nothing: drop the raise state at once.
            self.free_raise.reset();
            self.follow_boost.reset();
        }

        // Launch from a standstill and leaving a turn by driving personality.
        let before = planner.target_acceleration;
        if let Some((out, stop)) = self.launch_limit(
            input,
            Self::allowed(input, reset),
            before,
            planner.should_stop,
            dt,
        ) {
            if out < before && out.is_finite() {
                planner.desired_acceleration = planner.desired_acceleration.min(out);
                planner.target_speed = planner.target_speed.min((speed + out * dt).max(0.));
                planner.target_acceleration = out;
            }
            planner.should_stop = stop;
            if stop {
                planner.target_speed = 0.;
                planner.desired_acceleration = planner.desired_acceleration.min(0.);
            }
        }
    }
}

fn t_follow(personality: KovaPersonality) -> f64 {
    openpilot_kova_control::follow_boost::t_follow(personality)
}

/// Re-reads `ControlMode` and the Kova switches while the car is stopped with
/// the cruise off (`safe`), so a choice in the 당근웹 도구 page applies without
/// a restart. Any other state leaves the running controller untouched: a
/// switch while engaged or moving could jump the plan, so it waits for the
/// next stopped, cruise-off frame. Returns Ok(true) when the adapter was
/// replaced (`Some(Kova)` <-> `None`, or a changed switch set).
pub fn sync_mode(
    kova: &mut Option<Kova>,
    params: &mut impl Parameters,
    safe: bool,
) -> Result<bool, Error> {
    if !safe {
        return Ok(false);
    }
    let text = params.text(openpilot_kova_control::PARAM_KEY)?;
    let mode = openpilot_kova_control::ControlMode::from_text(text.as_deref().unwrap_or("1"));
    let desired = if mode.is_kova() {
        Some(Switches::read(params)?)
    } else {
        None
    };
    if desired == kova.as_ref().map(Kova::switches) {
        return Ok(false);
    }
    *kova = desired.map(Kova::new);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::car_state::CarState;
    use crate::carrot;
    use crate::model::Model;
    use crate::radar::Radar;
    use openpilot_cereal::car_capnp::car_control::actuators::LongControlState;
    use std::collections::HashMap;

    #[test]
    fn the_personality_maps_one_to_one() {
        assert_eq!(
            kova_personality(Personality::Aggressive),
            KovaPersonality::Aggressive
        );
        assert_eq!(
            kova_personality(Personality::MoreRelaxed),
            KovaPersonality::MoreRelaxed
        );
        let mut k = Kova::new(Switches::default());
        k.set_personality(KovaPersonality::Relaxed);
        assert_eq!(k.personality, KovaPersonality::Relaxed);
        assert_eq!(t_follow(KovaPersonality::Standard), 1.45);
    }

    /// Only the three switch keys, read as the daemons read them.
    struct Settings {
        values: HashMap<&'static str, String>,
    }
    impl Settings {
        fn with(pairs: &[(&'static str, &str)]) -> Self {
            Self {
                values: pairs
                    .iter()
                    .map(|(key, value)| (*key, (*value).to_owned()))
                    .collect(),
            }
        }
    }
    impl Parameters for Settings {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(0)
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn text(&mut self, key: &'static str) -> Result<Option<String>, Error> {
            Ok(self.values.get(key).cloned())
        }
        fn boolean_or(&mut self, key: &'static str, default: bool) -> Result<bool, Error> {
            Ok(match self.values.get(key) {
                None => default,
                Some(value) => value.trim() != "0",
            })
        }
    }

    #[test]
    fn the_switches_are_on_by_default_and_off_when_the_web_writes_zero() {
        let all = Switches::read(&mut Settings::with(&[])).unwrap();
        assert_eq!(all, Switches::default());
        assert!(all.curve && all.approach && all.launch);
        assert_eq!(
            openpilot_params::metadata(CURVE_SWITCH).unwrap().default,
            Some("1")
        );
        assert_eq!(
            openpilot_params::metadata(APPROACH_SWITCH).unwrap().default,
            Some("1")
        );
        assert_eq!(
            openpilot_params::metadata(LAUNCH_SWITCH).unwrap().default,
            Some("1")
        );
        let off = Switches::read(&mut Settings::with(&[
            (CURVE_SWITCH, "0"),
            (APPROACH_SWITCH, "0"),
            (LAUNCH_SWITCH, "0"),
        ]))
        .unwrap();
        assert_eq!(
            off,
            Switches {
                curve: false,
                approach: false,
                launch: false
            }
        );
    }

    #[test]
    fn the_personality_limit_only_caps_acceleration_never_a_deceleration() {
        let kova = Kova::new(Switches::default());
        let (a_min, a_max) = cruise_accel_limits(KovaPersonality::Standard, 20.);
        assert!(a_min < 0., "{a_min}");
        assert!(a_max > 0., "{a_max}");
        // A cruise or navigation deceleration is never weakened by the floor.
        assert_eq!(kova.personality_target(20., -2.0), -2.0);
        assert_eq!(kova.personality_target(20., a_min), a_min);
        // Only an acceleration above the ceiling comes down.
        assert_eq!(kova.personality_target(20., a_max + 0.5), a_max);
        assert_eq!(kova.personality_target(20., 0.5), 0.5);
    }

    fn input<'a>(car: &'a CarState, model: &'a Model, radar: &'a Radar) -> Input<'a> {
        Input {
            carrot: carrot::Input {
                car,
                model,
                radar,
                personality: Personality::Standard,
                navigation: None,
                navigation_receive_time: None,
                mode_checks: true,
                lane_valid: false,
                model_ns: 0,
                radar_ns: 0,
                pose_ns: 0,
                pose_valid: false,
                yaw_rate: 0.,
            },
            enabled: true,
            experimental: false,
            control_state: LongControlState::Pid,
            force_deceleration: false,
            desired_curvature: 0.,
            curvature: 0.,
            coasting_checks: true,
            navigation_seen: false,
            tesla: Default::default(),
            noo: None,
            long_active_checks: true,
            boot_ns: 1_000_000_000,
            queue_checks: false,
            moving_lead_checks: false,
        }
    }

    /// A model path along a 40 m radius bend at 20 m/s.
    fn bend(model: &mut Model) {
        let speed = 20.;
        let curvature = 1. / 40.;
        for i in 0..121 {
            let t = i as f64 * 0.05;
            let angle = curvature * speed * t;
            model.position.t.push(t);
            model.position.x.push(angle.sin() / curvature);
            model.position.y.push((1. - angle.cos()) / curvature);
            model.velocity.x.push(speed);
            model.orientation_rate.z.push(curvature * speed);
        }
    }

    #[test]
    fn curve_off_leaves_the_cruise_untouched_and_keeps_no_cap() {
        let car = CarState {
            v_ego: 20.,
            ..CarState::default()
        };
        let mut model = Model::default();
        bend(&mut model);
        let radar = Radar::default();
        let input = input(&car, &model, &radar);

        let mut off = Kova::new(Switches {
            curve: false,
            ..Switches::default()
        });
        assert_eq!(off.cap_cruise(&input, 20.), 20.);
        assert!(off.curve_cap().is_none());

        let mut on = Kova::new(Switches::default());
        let capped = on.cap_cruise(&input, 20.);
        assert!(capped < 20., "{capped}");
        assert_eq!(on.curve_cap(), Some(capped));
    }

    #[test]
    fn resetting_the_long_control_drops_the_curve_cap() {
        let car = CarState {
            v_ego: 20.,
            ..CarState::default()
        };
        let mut model = Model::default();
        bend(&mut model);
        let radar = Radar::default();
        let input = input(&car, &model, &radar);
        let mut kova = Kova::new(Switches::default());
        assert!(kova.cap_cruise(&input, 20.) < 20.);
        kova.reset_curve();
        assert!(kova.curve_cap().is_none());
    }

    #[test]
    fn approach_off_brakes_for_no_one_and_on_brakes_early() {
        let car = CarState {
            v_ego: 25.,
            ..CarState::default()
        };
        let model = Model::default();
        let mut radar = Radar::default();
        radar.lead_one.status = true;
        radar.lead_one.d_rel = 60.;
        radar.lead_one.v_lead = 20.;
        let input = input(&car, &model, &radar);

        let mut off = Kova::new(Switches {
            approach: false,
            ..Switches::default()
        });
        assert_eq!(off.approach_decel(&input, true, 0., 0.05), None);

        let mut on = Kova::new(Switches::default());
        let decel = on.approach_decel(&input, true, 0., 0.05);
        let decel = decel.expect("an early approach");
        assert!(decel < 0., "{decel}");
    }

    #[test]
    fn launch_off_leaves_the_target_alone_and_on_limits_a_turn() {
        // 60 km/h through a 20 m radius bend: lateral acceleration well over
        // the 1 m/s² turn entry, so the profile caps acceleration.
        let car = CarState {
            v_ego: 16.67,
            ..CarState::default()
        };
        let model = Model::default();
        let radar = Radar::default();
        let mut input = input(&car, &model, &radar);
        input.curvature = 0.05;

        let mut off = Kova::new(Switches {
            launch: false,
            ..Switches::default()
        });
        assert_eq!(off.launch_limit(&input, true, 1., false, 0.05), None);

        let mut on = Kova::new(Switches::default());
        let (out, stop) = on
            .launch_limit(&input, true, 1., false, 0.05)
            .expect("a turn limit");
        assert!(out < 1., "{out}");
        assert!(!stop);
    }

    /// A model path on a circle of `radius` m (+ right) at `speed` m/s on a
    /// 33-point time grid (0.2 s apart).
    fn path(model: &mut Model, radius: f64, speed: f64) {
        for i in 0..33 {
            let t = i as f64 * 0.2;
            let angle = speed * t / radius;
            model.position.t.push(t);
            model.position.x.push(radius * angle.sin());
            model.position.y.push(radius * (1. - angle.cos()));
            model.velocity.t.push(t);
            model.velocity.x.push(speed);
            model.orientation_rate.z.push(speed / radius);
        }
    }

    /// A straight model path at `speed` m/s (33 points).
    fn straight(model: &mut Model, speed: f64) {
        for i in 0..33 {
            let t = i as f64 * 0.2;
            model.position.t.push(t);
            model.position.x.push(speed * t);
            model.position.y.push(0.);
            model.velocity.t.push(t);
            model.velocity.x.push(speed);
            model.orientation_rate.z.push(0.);
        }
    }

    #[test]
    fn curve_steer_decel_drops_the_cap_floor_to_12_only_over_the_steering_limit() {
        // 20 m/s into a 30 m radius bend: lateral 13.3 m/s² > 0.9 * 3.0, over
        // the steering limit.
        let car = CarState {
            v_ego: 20.,
            ..CarState::default()
        };
        let mut model = Model::default();
        path(&mut model, 30., 20.);
        let radar = Radar::default();
        let base = input(&car, &model, &radar);
        let mut kova = Kova::new(Switches::default());
        let capped = kova.cap_cruise(&base, 25.);
        assert!(capped < 20., "{capped}");
        assert!(kova.curve_steer_decel());
        // Following the cap: the candidate ramps down past the cruise -0.5 to
        // the -1.2 floor (CURVE_STEER_DECEL_MPS2).
        let mut lowest: f64 = 0.;
        for _ in 0..200 {
            if let Some(a) = kova.curve_cap_accel(&base, 0., 0.05) {
                lowest = lowest.min(a);
            }
        }
        assert!(
            (lowest + CURVE_STEER_DECEL_MPS2).abs() < 1e-6,
            "lowest {lowest}"
        );
        // Switch off: no cap, no candidate.
        let mut off = Kova::new(Switches {
            curve: false,
            ..Switches::default()
        });
        assert_eq!(off.cap_cruise(&base, 25.), 25.);
        assert!(!off.curve_steer_decel());
        assert_eq!(off.curve_cap_accel(&base, 0., 0.05), None);
    }

    #[test]
    fn a_gentle_bend_keeps_the_cruise_05_cap_floor() {
        // 26 m/s into a 300 m radius bend: 2.25 m/s² < 0.9 * 3.0 — capped by
        // the curve limiter, but not over the steering limit.
        let car = CarState {
            v_ego: 26.,
            ..CarState::default()
        };
        let mut model = Model::default();
        path(&mut model, 300., 26.);
        let radar = Radar::default();
        let base = input(&car, &model, &radar);
        let mut kova = Kova::new(Switches::default());
        let capped = kova.cap_cruise(&base, 30.);
        assert!(capped < 26., "{capped}");
        assert!(!kova.curve_steer_decel());
        let mut lowest: f64 = 0.;
        for _ in 0..200 {
            if let Some(a) = kova.curve_cap_accel(&base, 0., 0.05) {
                lowest = lowest.min(a);
            }
        }
        assert!((lowest - A_CRUISE_MIN).abs() < 1e-6, "lowest {lowest}");
        // A straight road: no curve cap and no candidate.
        let mut straight_model = Model::default();
        straight(&mut straight_model, 26.);
        let straight_input = input(&car, &straight_model, &radar);
        let mut kova2 = Kova::new(Switches::default());
        assert_eq!(kova2.cap_cruise(&straight_input, 30.), 30.);
        assert_eq!(kova2.curve_cap_accel(&straight_input, 0., 0.05), None);
        assert!(!kova2.curve_steer_decel());
    }

    #[test]
    fn free_road_raise_lifts_the_plan_after_three_seconds_only_on_an_open_road() {
        let car = CarState {
            v_ego: 20.,
            ..CarState::default()
        };
        let mut model = Model::default();
        straight(&mut model, 20.);
        let radar = Radar::default();
        let base = input(&car, &model, &radar);
        let mut kova = Kova::new(Switches::default());
        // 3 s wait: the plan value stays.
        for _ in 0..59 {
            assert_eq!(kova.raise_accel(&base, 25., 0.2, false, true, false), None);
        }
        // After 3 s the candidate climbs at the raise jerk (0.6 m/s³) from the
        // plan's 0.2, capped by the personality's 0.7.
        let mut raised = None;
        for _ in 0..20 {
            if let Some(v) = kova.raise_accel(&base, 25., 0.2, false, true, false) {
                raised = Some(v);
                break;
            }
        }
        let raised = raised.expect("a free-road raise");
        assert!(raised > 0.2 && raised <= 0.7 + 1e-9, "{raised}");
        // A lead present holds the value at once.
        let mut with_lead = Radar::default();
        with_lead.lead_one.status = true;
        let lead_input = input(&car, &model, &with_lead);
        assert_eq!(
            kova.raise_accel(&lead_input, 25., 0.2, false, true, false),
            None
        );
        // A lane change or a curve cap holds it too.
        let mut kova2 = Kova::new(Switches::default());
        assert_eq!(kova2.raise_accel(&base, 25., 0.2, false, true, true), None);
        // At or over the set speed, or not allowed: nothing.
        let mut kova3 = Kova::new(Switches::default());
        assert_eq!(kova3.raise_accel(&base, 20., 0.2, false, true, false), None);
        assert_eq!(
            kova3.raise_accel(&base, 25., 0.2, false, false, false),
            None
        );
    }

    #[test]
    fn follow_boost_lifts_only_while_a_lead_pulls_away_beyond_the_gap() {
        let car = CarState {
            v_ego: 20.,
            ..CarState::default()
        };
        let mut model = Model::default();
        straight(&mut model, 20.);
        let mut radar = Radar::default();
        radar.lead_one.status = true;
        radar.lead_one.radar = true;
        radar.lead_one.radar_track_id = 5;
        radar.lead_one.d_rel = 40.; // well beyond the Standard following gap
        radar.lead_one.v_lead = 22.;
        radar.lead_one.a_lead_k = 0.5;
        radar.lead_one.model_prob = 0.9;
        let base = input(&car, &model, &radar);
        let mut kova = Kova::new(Switches::default());
        // free_accel holds (lead present); follow boost lifts the base 0.5.
        let mut boosted = None;
        for _ in 0..20 {
            if let Some(v) = kova.raise_accel(&base, 30., 0.5, false, true, false) {
                boosted = Some(v);
                break;
            }
        }
        let boosted = boosted.expect("a follow boost");
        assert!(boosted > 0.5, "{boosted}");
        let boost = kova.follow_boost.boost();
        assert!(boost > 0., "{boost}");
        // Standard: bias 0.15 + share 0.10 of the model accel, at most 0.20.
        assert!(boost <= 0.15 + 0.10 * 0.5 + 1e-9, "{boost}");
        assert!((boosted - (0.5 + boost)).abs() < 1e-12);
        // Inside the following gap the start door stays shut.
        let mut close = radar;
        close.lead_one.d_rel = 10.;
        let close_input = input(&car, &model, &close);
        let mut kova2 = Kova::new(Switches::default());
        for _ in 0..20 {
            assert_eq!(
                kova2.raise_accel(&close_input, 30., 0.5, false, true, false),
                None
            );
        }
    }

    #[test]
    fn the_launch_lead_observation_takes_nearby_radar_tracks_only() {
        let car = CarState {
            v_ego: 0.,
            ..CarState::default()
        };
        let model = Model::default();
        let mut radar = Radar::default();
        radar.lead_one.status = true;
        radar.lead_one.radar = true;
        radar.lead_one.radar_track_id = 7;
        radar.lead_one.d_rel = 10.;
        radar.lead_one.y_rel = 0.2;
        radar.lead_one.v_lead = 0.;
        radar.lead_one.model_prob = 0.8;
        let mut inp = input(&car, &model, &radar);
        inp.carrot.radar_ns = 2_000_000_000;
        let obs = Kova::lead_observation(&inp).expect("a radar lead");
        assert_eq!(obs.track_id, 7);
        assert_eq!(obs.distance_m, 10.);
        assert_eq!(obs.sample_ns, 2_000_000_000);
        // Farther than 20 m, over 1 m to the side, low model prob: none.
        for change in 0..3 {
            let mut r = radar;
            match change {
                0 => r.lead_one.d_rel = 25.,
                1 => r.lead_one.y_rel = 1.2,
                _ => r.lead_one.model_prob = 0.3,
            }
            let inp = input(&car, &model, &r);
            assert!(Kova::lead_observation(&inp).is_none(), "{change}");
        }
        // Not a radar track: none.
        let mut r = radar;
        r.lead_one.radar = false;
        assert!(Kova::lead_observation(&input(&car, &model, &r)).is_none());
    }

    #[test]
    fn the_control_mode_switches_only_while_cruise_is_off_and_stopped() {
        let mut params = Settings::with(&[("ControlMode", "2")]);
        let mut kova: Option<Kova> = None;
        // Not safe (engaged or moving): held, nothing changes.
        assert!(!sync_mode(&mut kova, &mut params, false).unwrap());
        assert!(kova.is_none());
        // Stopped and cruise off: switches at once, and the adapter is fresh.
        assert!(sync_mode(&mut kova, &mut params, true).unwrap());
        assert_eq!(kova.as_ref().unwrap().switches(), Switches::default());
        assert!(!sync_mode(&mut kova, &mut params, true).unwrap());
        // A sub-switch change waits for the safe frame, then reinitialises.
        params.values.insert(CURVE_SWITCH, "0".into());
        assert!(!sync_mode(&mut kova, &mut params, false).unwrap());
        assert!(kova.as_ref().unwrap().switches().curve);
        assert!(sync_mode(&mut kova, &mut params, true).unwrap());
        assert!(!kova.as_ref().unwrap().switches().curve);
        // Back to Rust: the adapter is dropped, only on a safe frame.
        params.values.insert("ControlMode", "1".into());
        assert!(!sync_mode(&mut kova, &mut params, false).unwrap());
        assert!(kova.is_some());
        assert!(sync_mode(&mut kova, &mut params, true).unwrap());
        assert!(kova.is_none());
        // A loose text is the Rust default the web page shows.
        params.values.insert("ControlMode", "2junk".into());
        assert!(!sync_mode(&mut kova, &mut params, true).unwrap());
        assert!(kova.is_none());
    }
}
