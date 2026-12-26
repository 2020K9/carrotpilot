use crate::{
    config::Torque,
    interface::ControlInterface,
    lateral::{Lateral, Log, Request},
    parameters::Parameters,
    torque_neural::Acceleration,
    Error,
};
use openpilot_control_policy::{math::interp, pid::Step};

/// Low-pass time constant of the error derivative used by the D term (s).
const ERROR_RATE_TAU_S: f64 = 0.08;
/// Sanity cap of the error rate (m/s^3) fed to the PID.
const ERROR_RATE_MAX: f64 = 50.;
impl Lateral {
    pub(crate) fn torque_update(
        &mut self,
        interface: &ControlInterface,
        params: &mut impl Parameters,
        request: Request<'_>,
    ) -> Result<(f64, f64, Log), Error> {
        let Request {
            vm,
            input,
            live,
            active,
            curvature,
            limited,
            curvature_limited,
            pif_enabled,
            pif_target,
            ..
        } = request;
        self.refresh(params)?;
        // The learner's gains (LateralPifApply, custom table off) slew in here.
        self.apply_pif(pif_enabled, pif_target);
        let cs = &input.car;
        if !active {
            self.have_error_prev = false;
            self.error_rate = 0.;
            return Ok((-0., cs.steer_angle, Log::default()));
        }
        let angle = vm.steer(-curvature, cs.speed, live.roll)?.to_degrees() + live.offset;
        let torque = self
            .torque
            .as_ref()
            .ok_or(Error::Contract("torque tuning"))?;
        let actual_vm = -vm.curvature(
            (cs.steer_angle - live.offset).to_radians(),
            cs.speed,
            live.roll,
        )?;
        let mut actual_jerk = 0.;
        let (actual, deadzone) = if torque.steering_angle {
            if interface.use_nnff || interface.use_nnff_lite {
                actual_jerk =
                    -vm.curvature(cs.steer_rate.to_radians(), cs.speed, 0.)? * cs.speed.powi(2);
            }
            (
                actual_vm,
                vm.curvature(torque.deadzone.to_radians(), cs.speed, 0.)?
                    .abs(),
            )
        } else {
            (interp(cs.speed, &[2., 5.], &[actual_vm, 0.])?, 0.)
        };
        let desired_accel = curvature * cs.speed.powi(2);
        let actual_accel = actual * cs.speed.powi(2);
        let low = interp(cs.speed, &[0., 10., 20., 30.], &[15., 13., 10., 5.])?.powi(2);
        let acceleration = Acceleration {
            desired: desired_accel,
            actual: actual_accel,
            deadzone: deadzone * cs.speed.powi(2),
            actual_jerk,
            setpoint: desired_accel + low * curvature,
            measurement: actual_accel + low * actual,
        };
        // K9HighTorqueNonlinearLaf: `interface.torque` divides the accel by
        // `tuning.factor` for the feedforward and the P error alike, so one
        // scaled copy keeps both terms consistent. Off, or below the ramp,
        // keeps the stored torque untouched.
        let base_factor = f64::from(torque.factor);
        let factor = crate::high_torque_laf::effective_factor(
            base_factor,
            desired_accel,
            self.high_torque_laf,
        );
        let scaled = (factor != base_factor).then(|| Torque {
            factor: factor as f32,
            ..torque.clone()
        });
        let tuning = scaled.as_ref().unwrap_or(torque);
        let [error, feedforward] = self
            .neural
            .as_mut()
            .ok_or(Error::Contract("torque response"))?
            .response(interface, tuning, input, acceleration)?;
        let mut step = Step::new(error, cs.speed, feedforward);
        // Filtered error rate for the D term. Kd defaults to 0, so without a
        // learned Kd this term stays exactly zero (the output is unchanged).
        let raw_rate = if self.have_error_prev && error.is_finite() && self.error_prev.is_finite() {
            (error - self.error_prev) / crate::lateral::PIF_DT
        } else {
            0.
        };
        self.error_prev = error;
        self.have_error_prev = true;
        let alpha = crate::lateral::PIF_DT / (ERROR_RATE_TAU_S + crate::lateral::PIF_DT);
        self.error_rate += alpha * (raw_rate - self.error_rate);
        if !self.error_rate.is_finite() {
            self.error_rate = 0.;
        }
        step.error_rate = self.error_rate.clamp(-ERROR_RATE_MAX, ERROR_RATE_MAX);
        step.freeze = limited || cs.steering_pressed || cs.speed < 5.;
        let pid = self.pid.as_mut().ok_or(Error::Contract("torque PID"))?;
        let output = pid.update(step)?;
        let mut log = Log {
            active: true,
            error,
            p: pid.p,
            i: pid.i,
            d: pid.d,
            f: pid.f,
            output: -output,
            actual_accel,
            desired_accel,
            ..Log::default()
        };
        log.saturated = self.saturation(
            1. - output.abs() < 1e-3,
            cs,
            limited,
            curvature_limited,
            10.,
        );
        Ok((-output, angle, log))
    }
}
