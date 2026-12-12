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
}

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
    /// What the last refresh/live call actually applied (read by publication).
    pub applied: Applied,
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
            applied: Applied::default(),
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
    pub(crate) fn refresh(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        self.frame += 1;
        if !self.frame.is_multiple_of(10) {
            return Ok(());
        }
        let custom = params.integer("LateralTorqueCustom")?;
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
