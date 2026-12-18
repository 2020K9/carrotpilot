//! Kova longitudinal adapter for plannerd (Param `ControlMode` = 2).
//!
//! `ControlMode` is read once when plannerd starts, so the 당근웹 도구 choice
//! applies from the next start. In Kova mode the planner keeps its ACADOS MPC,
//! lead handling, stop-line signals and carrot cruise/navigation, and adds the
//! KovaPilot pieces:
//!   * curve slowdown (`openpilot_kova_control::curve`): a vision curve speed
//!     cap from the model path caps the cruise speed the MPC aims for;
//!   * early approach to a slower lead and stopped-lead-free launch/turn
//!     profile (`approach`, `launch`) lower the target acceleration after the
//!     plan is made (min only; deceleration from the MPC is never weakened);
//!   * driving personality tables (`personality`): the cruise candidate's
//!     acceleration limits when the plan is the cruise (not a lead).
//! Free-road raise and follow boost are ported in the crate with tests; this
//! planner has no separate model candidate in its min (the MPC drives the set
//! speed itself), so they are not applied here.

use crate::longitudinal_planner::{Input, LongitudinalPlanner};
use crate::types::{MpcSource, Personality, PlannerMode};
use openpilot_kova_control::approach::{Approach, Lead as ApproachLead};
use openpilot_kova_control::curve::{estimate_curve, CurveLimits, CurveLimiter};
use openpilot_kova_control::launch::LaunchProfile;
use openpilot_kova_control::personality::{cruise_accel_limits, Personality as KovaPersonality};

pub fn kova_personality(p: Personality) -> KovaPersonality {
    match p {
        Personality::Aggressive => KovaPersonality::Aggressive,
        Personality::Standard => KovaPersonality::Standard,
        Personality::Relaxed => KovaPersonality::Relaxed,
        Personality::MoreRelaxed => KovaPersonality::MoreRelaxed,
    }
}

pub struct Kova {
    curve: CurveLimiter,
    launch: LaunchProfile,
    approach: Approach,
    personality: KovaPersonality,
    /// The target acceleration given last frame (launch rise base).
    previous_accel: f64,
}

impl Default for Kova {
    fn default() -> Self {
        Self::new()
    }
}

impl Kova {
    pub fn new() -> Self {
        let personality = KovaPersonality::Standard;
        Self {
            curve: CurveLimiter::new(0.8),
            launch: LaunchProfile::for_personality(personality),
            approach: Approach::default(),
            personality,
            previous_accel: 0.,
        }
    }

    pub fn set_personality(&mut self, p: KovaPersonality) {
        if p != self.personality {
            self.personality = p;
            self.launch
                .set_reaction(openpilot_kova_control::personality::launch_profile(p));
        }
    }

    /// Curve slowdown: the cruise speed the MPC aims for, capped by the
    /// vision curve limiter. `cruise` and the result are m/s.
    pub fn cap_cruise(&mut self, input: &Input<'_>, cruise: f64) -> f64 {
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
            Some(cap) => cruise.min(cap),
            None => cruise,
        }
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

    /// Applies the early-approach, cruise-personality and launch/turn limits
    /// to the plan the MPC made. Only lowers the target; the caller applies the
    /// stop-line and signal constraints afterwards.
    pub fn apply(
        &mut self,
        planner: &mut LongitudinalPlanner,
        input: &Input<'_>,
        reset: bool,
    ) {
        let car = input.carrot.car;
        let speed = car.v_ego;
        let personality = kova_personality(input.carrot.personality);
        self.set_personality(personality);
        let dt = planner.dt();
        let now_ns = i64::try_from(input.boot_ns).unwrap_or(i64::MAX);

        // Driving personality: the cruise candidate's acceleration limits when
        // the plan is not following a lead (kova_personaccel_1204).
        if planner.mpc.mode == PlannerMode::Acc
            && matches!(planner.mpc.source, MpcSource::Cruise)
            && !reset
            && !input.force_deceleration
            && speed.is_finite()
        {
            let (a_min, a_max) = cruise_accel_limits(personality, speed);
            // An active curve cap deceleration is never weakened by the cruise
            // a_min (KovaPilot's speed caps ignore the personality limit).
            let low = if self.curve.cap().is_some() {
                a_min.min(planner.target_acceleration)
            } else {
                a_min
            };
            let clamped = planner.target_acceleration.clamp(low, a_max);
            if clamped != planner.target_acceleration {
                if clamped < planner.target_acceleration {
                    planner.desired_acceleration =
                        planner.desired_acceleration.min(clamped);
                    planner.target_speed =
                        planner.target_speed.min((speed + clamped * dt).max(0.));
                }
                planner.target_acceleration = clamped;
            }
        }

        // Early approach to a slower lead (get_approach_decel): one more braking
        // candidate in the minimum.
        let approach_enabled = Self::allowed(input, reset);
        let leads = [
            ApproachLead {
                present: input.carrot.radar.lead_one.status,
                d_rel: input.carrot.radar.lead_one.d_rel,
                v_lead: input.carrot.radar.lead_one.v_lead,
            },
            ApproachLead {
                present: input.carrot.radar.lead_two.status,
                d_rel: input.carrot.radar.lead_two.d_rel,
                v_lead: input.carrot.radar.lead_two.v_lead,
            },
        ];
        let a_others = if planner.target_acceleration.is_finite() {
            planner.target_acceleration
        } else {
            0.
        };
        if let Some(a_approach) = self.approach.update(
            leads,
            speed,
            t_follow(personality),
            self.previous_accel,
            approach_enabled && !planner.should_stop,
            a_others,
            dt,
        ) {
            if a_approach < planner.target_acceleration {
                let out = a_approach;
                planner.desired_acceleration = planner.desired_acceleration.min(out);
                planner.target_speed =
                    planner.target_speed.min((speed + out * dt).max(0.));
                planner.target_acceleration = out;
            }
        }

        // Launch from a standstill and leaving a turn by driving personality.
        let allowed = Self::allowed(input, reset);
        let curvature = if allowed {
            Self::turn_curvature(input)
        } else {
            0.
        };
        let standing = car.standstill && speed.abs() < 0.1;
        let lat_accel = speed * speed * curvature;
        let before = planner.target_acceleration;
        let (out, stop) = self.launch.constrain(
            allowed,
            standing,
            speed,
            planner.should_stop,
            before,
            self.previous_accel,
            now_ns,
            dt,
            lat_accel,
            curvature,
        );
        if out < before {
            if out.is_finite() {
                planner.desired_acceleration = planner.desired_acceleration.min(out);
                planner.target_speed =
                    planner.target_speed.min((speed + out * dt).max(0.));
                planner.target_acceleration = out;
            }
        }
        planner.should_stop = stop;
        if stop {
            planner.target_speed = 0.;
            planner.desired_acceleration = planner.desired_acceleration.min(0.);
        }
        if out.is_finite() {
            self.previous_accel = out;
        }
    }
}

fn t_follow(personality: KovaPersonality) -> f64 {
    openpilot_kova_control::follow_boost::t_follow(personality)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_personality_maps_one_to_one() {
        assert_eq!(kova_personality(Personality::Aggressive), KovaPersonality::Aggressive);
        assert_eq!(kova_personality(Personality::MoreRelaxed), KovaPersonality::MoreRelaxed);
        let mut k = Kova::new();
        k.set_personality(KovaPersonality::Relaxed);
        assert_eq!(k.personality, KovaPersonality::Relaxed);
        assert_eq!(t_follow(KovaPersonality::Standard), 1.45);
    }
}
