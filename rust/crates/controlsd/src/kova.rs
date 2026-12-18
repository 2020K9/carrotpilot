//! Kova steering adapter for controlsd (Param `ControlMode` = 2).
//!
//! `ControlMode` is read once when controlsd starts, so a choice made in the
//! 당근웹 도구 page while parked applies from the next start. In Kova mode the
//! laneless curvature correction comes from `openpilot-kova-control` (the
//! KovaPilot lane centering: lane-centre pursuit/integral above 30 km/h and
//! the learned low-speed centring below it) in place of carrot's centering,
//! lane-change boost, pocket hold and curve/turn gains. Everything else stays
//! the Rust controller: the model curvature base, the laneless smoothing, the
//! curvature limits, the lateral PID/torque with the K9 tuning, PIF, the
//! 당근 내비 lane-line speed, the HUD and the vehicle parameters.

use crate::config::Config;
use crate::inputs::Inputs;
use crate::parameters::Parameters;
use crate::Error;
use openpilot_kova_control::centering::{Inputs as CenteringInputs, LaneCentering, LEARNED_PARAM};
use openpilot_kova_control::{ControlMode, PARAM_KEY};

/// The controller selected at this start (read once).
pub fn control_mode(params: &mut impl Parameters) -> ControlMode {
    ControlMode::from_param(i64::from(params.integer_or(PARAM_KEY, 1).unwrap_or(1)))
}

pub struct Kova {
    lane: LaneCentering,
}

impl Kova {
    /// `None` in Rust mode (the default): nothing of KovaPilot runs.
    pub fn new(
        config: &Config,
        params: &mut impl Parameters,
    ) -> Result<Option<Self>, Error> {
        if !control_mode(params).is_kova() {
            return Ok(None);
        }
        // KovaPilot ties the low-speed learner to the car and the driving model.
        // controlsd has no model hash, so the model name Params (if set) is the
        // key, else "default"; the car fingerprint is the CarParams one.
        let model_key = params
            .string("NNFFModelName")?
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "default".to_owned());
        let mut lane = LaneCentering::new(0.01);
        lane.set_model(&config.fingerprint, &model_key);
        if let Some(text) = params.string(LEARNED_PARAM)? {
            lane.restore_learned(&text);
        }
        Ok(Some(Self { lane }))
    }

    /// The curvature to add to the model's this frame.
    pub fn update(
        &mut self,
        input: &Inputs,
        lateral: bool,
        params: &mut impl Parameters,
    ) -> Result<f64, Error> {
        let model = &input.model;
        let cs = &input.car;
        let shape_ok = model.lane_x.len() == 33
            && model.left_y.len() == 33
            && model.right_y.len() == 33
            && model.path_x.len() == 33
            && model.path_y.len() == 33;
        self.lane.set_shape_ok(shape_ok);
        let desire: f64 = model.desire.iter().skip(1).take(4).sum();
        let correction = self.lane.step(&CenteringInputs {
            lat_active: lateral,
            speed: cs.speed,
            steering_pressed: cs.steering_pressed,
            driver_blinker: cs.blinker,
            lane_change: model.lane_change,
            auto_lane_change: false,
            returning: false,
            nav_turn_signal: false,
            desire,
            model_curvature: model.desired_curvature,
            lane_x: &model.lane_x,
            left_y: &model.left_y,
            right_y: &model.right_y,
            left_prob: model.left_prob,
            right_prob: model.right_prob,
            path_x: &model.path_x,
            path_y: &model.path_y,
            shape_ok,
        });
        if let Some(text) = self.lane.take_pending_save() {
            params.put_string(LEARNED_PARAM, &text)?;
        }
        Ok(correction)
    }

    /// Steering off (or lane-line / MEB mode): the centring resets as KovaPilot
    /// does when latActive is off; what the low-speed learner learned stays.
    pub fn reset(&mut self) {
        self.lane.reset();
    }

    pub fn state_name(&self) -> &'static str {
        self.lane.state.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Tuning};
    use openpilot_kova_control::centering::State;

    struct Fake {
        mode: i32,
        model: Option<String>,
        learned: Option<String>,
        saved: Option<String>,
    }
    impl Fake {
        fn new(mode: i32) -> Self {
            Self {
                mode,
                model: None,
                learned: None,
                saved: None,
            }
        }
    }
    impl Parameters for Fake {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(self.mode)
        }
        fn integer_or(&mut self, key: &'static str, default: i32) -> Result<i32, Error> {
            if key == PARAM_KEY {
                Ok(self.mode)
            } else {
                Ok(default)
            }
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn boolean(&mut self, _: &'static str) -> Result<bool, Error> {
            Ok(false)
        }
        fn string(&mut self, key: &'static str) -> Result<Option<String>, Error> {
            Ok(match key {
                "NNFFModelName" => self.model.clone(),
                LEARNED_PARAM => self.learned.clone(),
                _ => None,
            })
        }
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
        fn put_string(&mut self, key: &'static str, value: &str) -> Result<(), Error> {
            if key == LEARNED_PARAM {
                self.saved = Some(value.to_owned());
            }
            Ok(())
        }
    }

    fn config() -> Config {
        Config {
            fingerprint: "KIA_K9".into(),
            brand: "hyundai".into(),
            flags: 0,
            ext_flags: 0,
            passive: false,
            firmware: String::new(),
            physical: openpilot_control_policy::vehicle::Physical {
                mass: 0.,
                inertia: 0.,
                wheelbase: 0.,
                center_front: 0.,
                rear_ratio: 0.,
                stiffness_front: 0.,
                stiffness_rear: 0.,
                steer_ratio: 0.,
            },
            angle: false,
            tuning: Tuning::Other,
            long_gains: openpilot_control_policy::pid::Gains::constants(0., 0., 0.),
            min_steer_speed: 0.,
            standstill_steering: false,
            saturation_time: 0.,
            starting_state: false,
            starting_speed: 0.,
            stop_accel: 0.,
            start_accel: 0.,
            stop_rate: 0.,
            openpilot_long: false,
            pcm_cruise: false,
            steer_delay: 0.,
            bus_offset: 0,
        }
    }

    #[test]
    fn the_control_mode_parameter_is_registered_and_defaults_to_rust() {
        assert!(openpilot_params::metadata(PARAM_KEY).is_some());
        assert!(openpilot_params::metadata(LEARNED_PARAM).is_some());
        assert_eq!(openpilot_params::metadata(PARAM_KEY).unwrap().default, Some("1"));
        let mut params = Fake::new(1);
        assert_eq!(control_mode(&mut params), ControlMode::Rust);
        assert!(Kova::new(&config(), &mut params).unwrap().is_none());
        let mut params = Fake::new(2);
        assert_eq!(control_mode(&mut params), ControlMode::Kova);
        assert!(Kova::new(&config(), &mut params).unwrap().is_some());
    }

    #[test]
    fn kova_mode_centres_the_lane_and_rust_mode_never_runs() {
        let xs: Vec<f64> = (0..33)
            .map(|i| 192. * (i as f64 / 32.) * (i as f64 / 32.))
            .collect();
        let mut input = Inputs::default();
        input.car.speed = 70. / 3.6;
        input.model.desired_curvature = 0.;
        input.model.lane_x = xs.clone();
        input.model.left_y = xs.iter().map(|_| 0.19 - 1.75).collect();
        input.model.right_y = xs.iter().map(|_| 0.19 + 1.75).collect();
        input.model.path_x = xs.clone();
        input.model.path_y = xs.iter().map(|_| 0.).collect();
        input.model.left_prob = 0.9;
        input.model.right_prob = 0.9;

        let mut params = Fake::new(2);
        let mut kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        let mut last = 0.;
        for _ in 0..300 {
            last = kova.update(&input, true, &mut params).unwrap();
        }
        assert!(last > 0., "{last}");
        assert_eq!(kova.state_name(), "active");
        // steering off resets the centring
        assert_eq!(kova.update(&input, false, &mut params).unwrap(), 0.);
        kova.reset();
        assert_eq!(kova.state_name(), "idle");

        // Rust mode: no Kova object at all.
        let mut rust = Fake::new(1);
        assert!(Kova::new(&config(), &mut rust).unwrap().is_none());
        assert_eq!(State::Off.name(), "off");
    }
}
