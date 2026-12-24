//! Kova longitudinal adapter for plannerd (Param `ControlMode` = 2).
//!
//! `ControlMode` is read once when plannerd starts, so the 당근웹 도구 choice
//! applies from the next start. In Kova mode the planner keeps its ACADOS MPC,
//! lead handling, stop-line signals and carrot cruise/navigation, and adds the
//! KovaPilot pieces, each with its own 당근웹 도구 switch read at the same
//! start:
//!   * `KovaCurveSlowdown`: a vision curve speed cap from the model path caps
//!     the cruise speed the MPC aims for (`openpilot_kova_control::curve`);
//!   * `KovaApproachSlowdown`: early approach to a slower lead (`approach`)
//!     lowers the target acceleration after the plan is made (min only);
//!   * `KovaLaunchProfile`: stood-still launch and turn profile (`launch`) plus
//!     the driving personality's acceleration limit (`personality`).
//! Every piece only ever lowers the plan; the MPC's own deceleration, the
//! stop-line and the signal holds win as they are.
//! Free-road raise and follow boost are ported in the crate with tests; this
//! planner has no separate model candidate in its min (the MPC drives the set
//! speed itself), so they are not applied here. The 12/22–24 KovaPilot pieces
//! ported into the crate (`lead_restart`, the `launch` lead-go split and go
//! cap, `stand_creep`, `curve_steer_decel`, the follow boost doors) are as
//! faithful and tested there; this adapter keeps the plain launch call (no
//! candidate split, go cap off) until a model/others candidate split exists.
//! The early approach takes the frame's stop distance (`stop_dist`, 6 m default).

use crate::longitudinal_planner::{Input, LongitudinalPlanner};
use crate::parameters::Parameters;
use crate::types::{MpcSource, Personality, PlannerMode};
use crate::Error;
use openpilot_kova_control::approach::{Approach, Lead as ApproachLead};
use openpilot_kova_control::curve::{estimate_curve, CurveLimiter, CurveLimits};
use openpilot_kova_control::launch::LaunchProfile;
use openpilot_kova_control::personality::{cruise_accel_limits, Personality as KovaPersonality};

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
    }

    /// Curve slowdown: the cruise speed the MPC aims for, capped by the vision
    /// curve limiter. `cruise` and the result are m/s. With the switch off the
    /// cruise is returned untouched and no state is kept.
    pub fn cap_cruise(&mut self, input: &Input<'_>, cruise: f64) -> f64 {
        if !self.switches.curve {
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

    /// Launch from a standstill and leaving a turn by driving personality: the
    /// (target acceleration, stop request) to apply, or None with the switch
    /// off (the plan stays the MPC's).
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
        let speed = car.v_ego;
        let now_ns = i64::try_from(input.boot_ns).unwrap_or(i64::MAX);
        let curvature = if allowed {
            Self::turn_curvature(input)
        } else {
            0.
        };
        let standing = car.standstill && speed.abs() < 0.1;
        let lat_accel = speed * speed * curvature;
        let (out, stop) = self.launch.constrain(
            allowed,
            standing,
            speed,
            should_stop,
            target_accel,
            self.previous_accel,
            now_ns,
            dt,
            lat_accel,
            curvature,
        );
        if out.is_finite() {
            self.previous_accel = out;
        }
        Some((out, stop))
    }

    /// Applies the curve personality limit, the early approach and the
    /// launch/turn limits to the plan the MPC made. Only lowers the target; the
    /// caller applies the stop-line and signal constraints afterwards.
    pub fn apply(&mut self, planner: &mut LongitudinalPlanner, input: &Input<'_>, reset: bool) {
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
}
