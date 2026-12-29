use crate::{
    config::{Config, Torque, Tuning},
    inputs::{CarState, Inputs, LiveParameters},
    interface::ControlInterface,
    parameters::Parameters,
    torque_neural::Neural,
    Error,
};
use openpilot_control_policy::{
    math::clip,
    pid::{Gain, Pid, Step},
    vehicle::VehicleModel,
};

/// The torque tuning this controller has in hand right now: the car's values,
/// the LateralTorque* keys when LateralTorqueCustom is on, or the live
/// estimate. Recorded per frame for the drive log (see applied.rs).
#[derive(Clone, Copy)]
pub struct Applied {
    pub custom: i32,
    /// The p/i/f/d below came from the LateralTorque* keys.
    pub custom_gains: bool,
    pub factor: f32,
    pub friction: f32,
    pub offset: f32,
    /// 0 = the carParams table, 1 = the live estimate, 2 = the LateralTorque*
    /// keys. Set where the coefficients are actually changed, not inferred from
    /// the param value later.
    pub source: i32,
    pub p: f32,
    pub i: f32,
    pub f: f32,
    pub d: f32,
}

impl Default for Applied {
    fn default() -> Self {
        // NaN: this tuning kind has no such value (an angle car has no torque
        // table), and the log must not read as a real zero.
        Self {
            custom: 0,
            custom_gains: false,
            factor: f32::NAN,
            friction: f32::NAN,
            offset: f32::NAN,
            source: 0,
            p: f32::NAN,
            i: f32::NAN,
            f: f32::NAN,
            d: f32::NAN,
        }
    }
}

/// A gain coefficient as it is applied; a speed-scheduled gain (not used by the
/// torque tables this fork runs) has no single value and reads as NaN.
fn coefficient(gain: &Gain) -> f32 {
    if gain.x.len() <= 1 && gain.y.len() == 1 {
        gain.y[0] as f32
    } else {
        f32::NAN
    }
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub config: &'a Config,
    pub vm: &'a VehicleModel,
    pub input: &'a Inputs,
    pub live: &'a LiveParameters,
    pub active: bool,
    pub curvature: f64,
    pub limited: bool,
    pub curvature_limited: bool,
    /// LateralPifApply is on (P·I·F·D learning apply mode).
    pub pif_enabled: bool,
    /// The learner's gains [p, i, f, d] when it has enough driving evidence.
    pub pif_target: Option<[f64; 4]>,
}

/// Largest change of a learned gain per second: a jump from the vehicle
/// defaults to a learned gain takes seconds, not one frame.
pub const PIF_SLEW_P_PER_S: f64 = 0.02;
pub const PIF_SLEW_I_PER_S: f64 = 0.01;
pub const PIF_SLEW_F_PER_S: f64 = 0.02;
pub const PIF_SLEW_D_PER_S: f64 = 0.05;
/// The controller runs at 100 Hz.
pub const PIF_DT: f64 = 0.01;

#[derive(Default)]
pub struct Log {
    pub active: bool,
    pub angle: f64,
    pub rate: f64,
    pub desired: f64,
    pub error: f64,
    pub p: f64,
    pub i: f64,
    pub d: f64,
    pub f: f64,
    pub output: f64,
    pub actual_accel: f64,
    pub desired_accel: f64,
    /// `LateralTorqueState.effectiveLatAccelFactor`: the acceleration factor
    /// the torque model divided by this frame (after the
    /// K9HighTorqueNonlinearLaf ramp; the applied factor while inactive).
    pub effective_lat_accel_factor: f64,
    /// `LateralTorqueState.displayLatAccelFactor`: the full-range torque-gain
    /// lateral acceleration factor for the external HUD row (display only;
    /// see `high_torque_laf::display_factor`). The same base factor as above on
    /// an inactive frame.
    pub display_lat_accel_factor: f64,
    pub saturated: bool,
}
pub struct Lateral {
    pub saturation: f64,
    pub limit: f64,
    pub pid: Option<Pid>,
    pub torque: Option<Torque>,
    pub defaults: Option<Torque>,
    pub custom: i32,
    pub frame: u64,
    pub neural: Option<Neural>,
    /// K9HighTorqueNonlinearLaf mode (see `high_torque_laf.rs`): 0 off, 1 the
    /// high-torque nonlinear factor ramp, 2 the ramp plus the ±0.85
    /// feedforward cap and the saturation integral freeze.
    pub high_torque_laf: crate::high_torque_laf::Mode,
    /// What the last refresh/live call actually applied (read by publication).
    pub applied: Applied,
    /// The learner's gains currently replace the vehicle defaults.
    pub pif_applied: bool,
    /// Previous error and low-passed error rate for the PID D term.
    pub(crate) error_prev: f64,
    pub(crate) error_rate: f64,
    pub(crate) have_error_prev: bool,
}
impl Lateral {
    pub fn new(
        config: &Config,
        interface: &ControlInterface,
        params: &mut impl Parameters,
    ) -> Result<Self, Error> {
        let mut out = Self {
            saturation: 0.,
            limit: config.saturation_time,
            pid: None,
            torque: None,
            defaults: None,
            custom: 0,
            frame: 0,
            neural: None,
            high_torque_laf: crate::high_torque_laf::Mode::Off,
            applied: Applied::default(),
            pif_applied: false,
            error_prev: 0.,
            error_rate: 0.,
            have_error_prev: false,
        };
        if !config.angle {
            match &config.tuning {
                Tuning::Pid(gains) => out.pid = Some(Pid::new(gains.clone(), [-1., 1.])),
                Tuning::Torque(torque) => {
                    out.pid = Some(Pid::new(torque.gains.clone(), [-1., 1.]));
                    out.torque = Some(torque.clone());
                    out.defaults = Some(torque.clone());
                    out.custom = params.integer("LateralTorqueCustom")?;
                    out.neural = Some(Neural::new(config, interface, params)?);
                    out.high_torque_laf = crate::high_torque_laf::read(params);
                }
                Tuning::Other => return Err(Error::Contract("unsupported lateral tuning")),
            }
        }
        out.record();
        Ok(out)
    }
    /// Copy the values now in hand, so the log states what ran rather than what
    /// was configured at start-up (the LateralTorque* keys are read every 10
    /// frames, the live estimate every frame).
    fn record(&mut self) {
        if let Some(torque) = &self.torque {
            self.applied.factor = torque.factor;
            self.applied.friction = torque.friction;
            self.applied.offset = torque.offset;
        }
        if let Some(pid) = &self.pid {
            self.applied.p = coefficient(&pid.gains.p);
            self.applied.i = coefficient(&pid.gains.i);
            self.applied.f = pid.gains.f as f32;
            self.applied.d = coefficient(&pid.gains.d);
        }
        self.applied.custom = self.custom;
        self.applied.custom_gains = self.custom > 0;
    }
    pub fn reset(&mut self) {
        self.saturation = 0.;
        self.error_prev = 0.;
        self.error_rate = 0.;
        self.have_error_prev = false;
        if self.torque.is_none() {
            if let Some(pid) = &mut self.pid {
                pid.reset();
            }
        }
    }
    pub(crate) fn saturation(
        &mut self,
        saturated: bool,
        car: &CarState,
        limited: bool,
        curvature_limited: bool,
        minimum: f64,
    ) -> bool {
        if (saturated || curvature_limited)
            && car.speed > minimum
            && !limited
            && !car.steering_pressed
        {
            self.saturation += 0.01;
        } else {
            self.saturation -= 0.01;
        }
        self.saturation = clip(self.saturation, 0., self.limit);
        self.saturation > self.limit - 1e-3
    }
    pub fn live(&mut self, input: &Inputs) {
        if self.custom <= 0 && input.torque_checks && input.torque.use_params {
            if let Some(torque) = &mut self.torque {
                torque.factor = input.torque.factor;
                torque.offset = input.torque.offset;
                torque.friction = input.torque.friction;
                self.applied.source = 1;
            }
        }
        self.record();
    }
    /// Apply the P·I·F·D learner's gains (LateralTorqueCustom 0 only, so the
    /// manual table in `refresh` is never overridden). While `enabled` is on
    /// and a `target` exists, the PID gains slew towards it at the per-second
    /// limits; a gated frame (`target == None`) holds the current gains; once
    /// the switch is off they slew back to the vehicle defaults.
    pub(crate) fn apply_pif(&mut self, enabled: bool, target: Option<[f64; 4]>) {
        if self.custom > 0 {
            self.pif_applied = false;
            return;
        }
        let Some(defaults) = self.defaults.as_ref() else {
            return;
        };
        let defaults_gains = defaults.gains.clone();
        let (dp, di, df, dd) = (
            f64::from(coefficient(&defaults_gains.p)),
            f64::from(coefficient(&defaults_gains.i)),
            defaults_gains.f,
            f64::from(coefficient(&defaults_gains.d)),
        );
        if !(dp.is_finite() && di.is_finite() && df.is_finite() && dd.is_finite()) {
            return;
        }
        let desired = if enabled {
            match target {
                Some(values) if values.iter().all(|value| value.is_finite()) => values,
                // Not enough evidence or this frame is gated: hold.
                _ => return,
            }
        } else {
            if !self.pif_applied {
                return;
            }
            [dp, di, df, dd]
        };
        let Some(pid) = self.pid.as_mut() else {
            return;
        };
        let current = [
            f64::from(coefficient(&pid.gains.p)),
            f64::from(coefficient(&pid.gains.i)),
            pid.gains.f,
            f64::from(coefficient(&pid.gains.d)),
        ];
        if current.iter().any(|value| !value.is_finite()) {
            return;
        }
        let rates = [
            PIF_SLEW_P_PER_S,
            PIF_SLEW_I_PER_S,
            PIF_SLEW_F_PER_S,
            PIF_SLEW_D_PER_S,
        ];
        let mut next = [0.; 4];
        for (index, rate) in rates.iter().enumerate() {
            let limit = rate * PIF_DT;
            next[index] = current[index] + (desired[index] - current[index]).clamp(-limit, limit);
        }
        pid.gains.p = Gain::constant(next[0]);
        pid.gains.i = Gain::constant(next[1]);
        pid.gains.f = next[2];
        pid.gains.d = Gain::constant(next[3]);
        let at_defaults = !enabled
            && (next[0] - dp).abs() < 1e-9
            && (next[1] - di).abs() < 1e-9
            && (next[2] - df).abs() < 1e-9
            && (next[3] - dd).abs() < 1e-9;
        if at_defaults {
            pid.gains = defaults_gains;
        }
        self.pif_applied = !at_defaults;
        self.record();
    }
    /// `SteeringLearnReset`: put the P·I·F·D learner's applied gains back to the
    /// vehicle defaults at once (the learner itself is reset separately and
    /// holds defaults again until it has fresh evidence).
    pub(crate) fn reset_pif(&mut self) {
        if !self.pif_applied {
            return;
        }
        if let (Some(defaults), Some(pid)) = (self.defaults.as_ref(), self.pid.as_mut()) {
            pid.gains = defaults.gains.clone();
        }
        self.pif_applied = false;
        self.record();
    }
    pub(crate) fn refresh(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        self.frame += 1;
        if !self.frame.is_multiple_of(10) {
            return Ok(());
        }
        let custom = params.integer("LateralTorqueCustom")?;
        self.high_torque_laf = crate::high_torque_laf::read(params);
        let torque = self
            .torque
            .as_mut()
            .ok_or(Error::Contract("torque tuning"))?;
        let defaults = self
            .defaults
            .as_ref()
            .ok_or(Error::Contract("torque defaults"))?;
        if custom > 0 {
            torque.factor = (params.float("LateralTorqueAccelFactor")? * 0.001) as f32;
            torque.friction = (params.float("LateralTorqueFriction")? * 0.001) as f32;
            let p = params.float("LateralTorqueKpV")? * 0.01;
            let i = params.float("LateralTorqueKiV")? * 0.01;
            let f = params.float("LateralTorqueKf")? * 0.01;
            let d = params.float("LateralTorqueKd")? * 0.01;
            let pid = self.pid.as_mut().ok_or(Error::Contract("torque PID"))?;
            pid.gains.p = Gain::constant(p);
            pid.gains.i = Gain::constant(i);
            pid.gains.f = f;
            pid.gains.d = Gain::constant(d);
            torque.offset = defaults.offset;
        } else if self.custom > 0 {
            // Turned off (1 -> 0): back to the car's values, gains included.
            // carrot checked `> 1`, which the 0..1 setting never reaches, so
            // the custom values stayed until restart.
            torque.factor = defaults.factor;
            torque.friction = defaults.friction;
            torque.offset = defaults.offset;
            if let Some(pid) = self.pid.as_mut() {
                pid.gains = defaults.gains.clone();
            }
        }
        if custom > 0 {
            self.applied.source = 2;
        } else if self.custom > 0 {
            // The turn-off branch above restored the car's values.
            self.applied.source = 0;
        }
        self.custom = custom;
        self.record();
        Ok(())
    }
    pub fn update(
        &mut self,
        interface: &ControlInterface,
        params: &mut impl Parameters,
        request: Request<'_>,
    ) -> Result<(f64, f64, Log), Error> {
        let Request {
            config,
            vm,
            input,
            live,
            active,
            curvature,
            limited,
            curvature_limited,
            ..
        } = request;
        let cs = &input.car;
        if config.angle {
            let angle = if active {
                vm.steer(-curvature, cs.speed, live.roll)?.to_degrees() + live.offset
            } else {
                cs.steer_angle
            };
            let log = Log {
                active,
                angle: cs.steer_angle,
                desired: if cs.steering_pressed {
                    cs.steer_angle
                } else {
                    angle
                },
                saturated: self.saturation(
                    (angle - cs.steer_angle).abs() > 3.,
                    cs,
                    limited,
                    curvature_limited,
                    5.,
                ),
                ..Log::default()
            };
            return Ok((0., angle, log));
        }
        if self.torque.is_some() {
            return self.torque_update(interface, params, request);
        }
        let no_offset = vm.steer(-curvature, cs.speed, live.roll)?.to_degrees();
        let angle = no_offset + live.offset;
        let mut log = Log {
            angle: cs.steer_angle,
            rate: cs.steer_rate,
            desired: angle,
            error: angle - cs.steer_angle,
            ..Log::default()
        };
        let pid = self.pid.as_mut().ok_or(Error::Contract("lateral PID"))?;
        let output = if active {
            let mut step = Step::new(
                log.error,
                cs.speed,
                interface.identity.steer_feedforward(no_offset, cs.speed),
            );
            step.driver_override = cs.steering_pressed;
            let output = pid.update(step)?;
            log.active = true;
            log.p = pid.p;
            log.i = pid.i;
            log.f = pid.f;
            log.output = output;
            log.saturated = self.saturation(
                1. - output.abs() < 1e-3,
                cs,
                limited,
                curvature_limited,
                10.,
            );
            output
        } else {
            pid.reset();
            0.
        };
        Ok((output, angle, log))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_control_policy::pid::Gains;

    fn lateral_with_torque() -> Lateral {
        let gains = Gains::constants(1.0, 0.1, 1.0);
        let torque = Torque {
            gains: gains.clone(),
            factor: 2.3,
            offset: 0.,
            friction: 0.1,
            steering_angle: true,
            deadzone: 0.,
        };
        Lateral {
            saturation: 0.,
            limit: 0.5,
            pid: Some(Pid::new(gains.clone(), [-1., 1.])),
            torque: Some(torque.clone()),
            defaults: Some(torque),
            custom: 0,
            frame: 0,
            neural: None,
            high_torque_laf: crate::high_torque_laf::Mode::Off,
            applied: Applied::default(),
            pif_applied: false,
            error_prev: 0.,
            error_rate: 0.,
            have_error_prev: false,
        }
    }

    #[test]
    fn pif_gains_slew_towards_the_target_and_hold_when_gated() {
        let mut lateral = lateral_with_torque();
        for _ in 0..10 {
            lateral.apply_pif(true, Some([1.2, 0.2, 1.2, 0.5]));
        }
        // 10 frames = 0.1 s: P +0.002, I +0.001, F +0.002, D +0.005.
        assert!(
            (lateral.applied.p - 1.002).abs() < 1e-6,
            "p = {}",
            lateral.applied.p
        );
        assert!(
            (lateral.applied.i - 0.101).abs() < 1e-6,
            "i = {}",
            lateral.applied.i
        );
        assert!(
            (lateral.applied.f - 1.002).abs() < 1e-6,
            "f = {}",
            lateral.applied.f
        );
        assert!(
            (lateral.applied.d - 0.005).abs() < 1e-6,
            "d = {}",
            lateral.applied.d
        );
        assert!(lateral.pif_applied);
        let held = (
            lateral.applied.p,
            lateral.applied.i,
            lateral.applied.f,
            lateral.applied.d,
        );
        // Gated frame (target None while the switch is on): hold the gains.
        for _ in 0..100 {
            lateral.apply_pif(true, None);
        }
        assert_eq!(
            held,
            (
                lateral.applied.p,
                lateral.applied.i,
                lateral.applied.f,
                lateral.applied.d
            )
        );
    }

    #[test]
    fn pif_gains_return_to_defaults_when_switched_off() {
        let mut lateral = lateral_with_torque();
        for _ in 0..100 {
            lateral.apply_pif(true, Some([1.2, 0.2, 1.2, 0.5]));
        }
        assert!(lateral.pif_applied);
        assert!(lateral.applied.p > 1.01);
        for _ in 0..300 {
            lateral.apply_pif(false, None);
        }
        assert!((lateral.applied.p - 1.0).abs() < 1e-6);
        assert!((lateral.applied.i - 0.1).abs() < 1e-6);
        assert!((lateral.applied.f - 1.0).abs() < 1e-6);
        assert!(lateral.applied.d.abs() < 1e-6);
        assert!(!lateral.pif_applied);
    }

    #[test]
    fn custom_table_is_never_overridden_by_the_learner() {
        let mut lateral = lateral_with_torque();
        lateral.record();
        lateral.custom = 1;
        lateral.apply_pif(true, Some([1.2, 0.2, 1.2, 0.5]));
        assert!((lateral.applied.p - 1.0).abs() < 1e-6);
        assert!(!lateral.pif_applied);
    }

    struct SwitchParams {
        high_torque_laf: i32,
        unregistered: bool,
    }
    impl Parameters for SwitchParams {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(0)
        }
        fn integer_or(&mut self, key: &'static str, _default: i32) -> Result<i32, Error> {
            assert_eq!(key, crate::high_torque_laf::KEY);
            if self.unregistered {
                return Err(openpilot_params::Error::UnknownKey(key.to_owned()).into());
            }
            Ok(self.high_torque_laf)
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn boolean(&mut self, _: &'static str) -> Result<bool, Error> {
            Ok(false)
        }
        fn string(&mut self, _: &'static str) -> Result<Option<String>, Error> {
            Ok(None)
        }
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }

    #[test]
    fn high_torque_switch_follows_the_ten_frame_torque_refresh() {
        use crate::high_torque_laf::Mode;
        let mut lateral = lateral_with_torque();
        let mut params = SwitchParams {
            high_torque_laf: 0,
            unregistered: false,
        };
        for _ in 0..9 {
            lateral.refresh(&mut params).unwrap();
        }
        assert_eq!(lateral.high_torque_laf, Mode::Off);
        params.high_torque_laf = 1;
        // Frame 10 is the torque refresh: the change applies within 0.1 s.
        lateral.refresh(&mut params).unwrap();
        assert_eq!(lateral.high_torque_laf, Mode::Existing);
        params.high_torque_laf = 2;
        for _ in 0..9 {
            lateral.refresh(&mut params).unwrap();
        }
        assert_eq!(lateral.high_torque_laf, Mode::Existing);
        lateral.refresh(&mut params).unwrap();
        assert_eq!(lateral.high_torque_laf, Mode::Integrated);
        params.high_torque_laf = 0;
        for _ in 0..9 {
            lateral.refresh(&mut params).unwrap();
        }
        assert_eq!(lateral.high_torque_laf, Mode::Integrated);
        lateral.refresh(&mut params).unwrap();
        assert_eq!(lateral.high_torque_laf, Mode::Off);
        // A read error (for example an unregistered key) is off, not a failed frame.
        params.high_torque_laf = 2;
        params.unregistered = true;
        for _ in 0..10 {
            lateral.refresh(&mut params).unwrap();
        }
        assert_eq!(lateral.high_torque_laf, Mode::Off);
    }

    #[test]
    fn reset_pif_returns_the_controller_to_the_vehicle_defaults() {
        let mut lateral = lateral_with_torque();
        for _ in 0..6000 {
            lateral.apply_pif(true, Some([1.5, 0.5, 1.3, 0.8]));
        }
        assert!(lateral.pif_applied);
        assert!((lateral.applied.p - 1.5).abs() < 1e-3);
        lateral.reset_pif();
        assert!(!lateral.pif_applied);
        assert_eq!(lateral.applied.p, 1.0);
        assert_eq!(lateral.applied.i, 0.1);
        assert_eq!(lateral.applied.f, 1.0);
        assert_eq!(lateral.applied.d, 0.0);
        // The learner holds defaults after a reset until it has fresh evidence.
        lateral.apply_pif(true, None);
        assert_eq!(lateral.applied.p, 1.0);
    }
}
