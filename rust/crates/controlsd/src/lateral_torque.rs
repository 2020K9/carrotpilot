use crate::{
    config::Torque,
    high_torque_laf::Mode,
    interface::ControlInterface,
    lateral::{Lateral, Log, Request},
    parameters::Parameters,
    torque_neural::Acceleration,
    Error,
};
use openpilot_control_policy::{
    math::interp,
    pid::{Pid, Step},
};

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
        // The applied acceleration factor in hand right now (menu value under
        // LateralTorqueCustom, else the live estimate); the high-torque ramp
        // scales it below. Published every frame as
        // LateralTorqueState.effectiveLatAccelFactor, inactive frames too.
        let base_factor = self
            .torque
            .as_ref()
            .map(|torque| f64::from(torque.factor))
            .unwrap_or(f64::NAN);
        if !active {
            self.have_error_prev = false;
            self.error_rate = 0.;
            return Ok((
                -0.,
                cs.steer_angle,
                Log {
                    effective_lat_accel_factor: base_factor,
                    display_lat_accel_factor: base_factor,
                    ..Log::default()
                },
            ));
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
        // scaled copy keeps both terms consistent. Modes 1 and 2 ramp the
        // factor; mode 0, or below the ramp, keeps the stored torque untouched.
        let mode = self.high_torque_laf;
        let factor = effective_lat_accel_factor(base_factor, desired_accel, mode, true);
        // 2026-12-30 (준이님 "전구간") external HUD row 2: the full-range torque-gain display curve
        // (moves on straights and gentle curves too); display only, the control factor is `factor`.
        let display_factor = crate::high_torque_laf::display_factor(base_factor, desired_accel);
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
        // Mode 2 (통합): clip the model feedforward to ±0.85 of the torque rail
        // so the rest stays with the P/I correction. Modes 0/1 keep it as is.
        let feedforward = crate::high_torque_laf::cap_feedforward(feedforward, mode);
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
        // Mode 2 (통합): while the PID's candidate output is at the ±1 (409)
        // rail with the error pushing further that way, hold the integral
        // (freeze) through the PID's own flag; an error of the other sign
        // still lets it unwind. Modes 0/1 never freeze from here.
        step.freeze |= integral_frozen(mode, pid, error, step.error_rate, feedforward, cs.speed)?;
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
            effective_lat_accel_factor: factor,
            display_lat_accel_factor: display_factor,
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

/// `LateralTorqueState.effectiveLatAccelFactor` for a frame: the acceleration
/// factor the torque model divides by. While steering (active) the
/// K9HighTorqueNonlinearLaf ramp scales the applied factor with the desired
/// lateral acceleration (mode 0, or at/below 2.0 m/s², keeps it as is); an
/// inactive frame publishes the applied factor unchanged. The HUD's row 2
/// reads `displayLatAccelFactor` (the full-range display curve,
/// `high_torque_laf::display_factor`) which moves below 2.0 m/s² too.
fn effective_lat_accel_factor(
    base_factor: f64,
    desired_accel: f64,
    mode: Mode,
    active: bool,
) -> f64 {
    if active {
        crate::high_torque_laf::effective_factor(base_factor, desired_accel, mode)
    } else {
        base_factor
    }
}

/// Mode 2's same-direction integral freeze, evaluated on the PID's own terms:
/// the candidate output this frame (`p + i_next + d + f`, before the PID's
/// clip to `[low, high]`) reaching the rail with the error pushing further
/// that way. Reuses the PID exactly as it will compute the frame (same gains,
/// same rate, same `interp`), so the decision agrees with what `Pid::update`
/// is about to do. Modes 0/1 return false without touching anything.
fn integral_frozen(
    mode: Mode,
    pid: &Pid,
    error: f64,
    error_rate: f64,
    feedforward: f64,
    speed: f64,
) -> Result<bool, Error> {
    if !mode.integrated() {
        return Ok(false);
    }
    let p = error * interp(speed, &pid.gains.p.x, &pid.gains.p.y)?;
    let d = error_rate * interp(speed, &pid.gains.d.x, &pid.gains.d.y)?;
    let f = feedforward * pid.gains.f;
    let i = pid.i + error * interp(speed, &pid.gains.i.x, &pid.gains.i.y)? * (1. / pid.rate);
    Ok(crate::high_torque_laf::freeze_integral(
        mode,
        p + i + d + f,
        error,
        pid.low,
        pid.high,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_control_policy::pid::Gains;

    /// A torque-table-like PID: P 1.0, I 0.5, D 0, F 1.0 on the ±1 rail.
    fn pid() -> Pid {
        Pid::new(Gains::constants(1.0, 0.5, 1.0), [-1., 1.])
    }

    /// One frame of the mode's torque path (cap + freeze + PID), at 20 m/s.
    fn frame(mode: Mode, pid: &mut Pid, error: f64, feedforward: f64) -> (f64, bool) {
        let feedforward = crate::high_torque_laf::cap_feedforward(feedforward, mode);
        let mut step = Step::new(error, 20., feedforward);
        step.freeze = integral_frozen(mode, pid, error, 0., feedforward, 20.).unwrap();
        (pid.update(step).unwrap(), step.freeze)
    }

    #[test]
    fn published_effective_factor_is_the_applied_factor_after_the_nonlinear_ramp() {
        // Inactive: the applied factor as is, whatever the ramp mode / accel.
        for mode in [Mode::Off, Mode::Existing, Mode::Integrated] {
            assert_eq!(effective_lat_accel_factor(2.1, 3.2, mode, false), 2.1);
        }
        // Mode 0: always the applied factor.
        assert_eq!(effective_lat_accel_factor(2.1, 3.2, Mode::Off, true), 2.1);
        // Modes 1 and 2: 1 below 2.0 m/s², the ramp in between, 1.35x at 3.2 m/s² and above.
        for mode in [Mode::Existing, Mode::Integrated] {
            assert_eq!(effective_lat_accel_factor(2.1, 1.9, mode, true), 2.1);
            assert!((effective_lat_accel_factor(2.1, 2.6, mode, true) - 2.1 * 1.175).abs() < 1e-12);
            assert!((effective_lat_accel_factor(2.1, 3.2, mode, true) - 2.1 * 1.35).abs() < 1e-12);
            assert!((effective_lat_accel_factor(2.5, -4.0, mode, true) - 2.5 * 1.35).abs() < 1e-12);
        }
        // A non-finite base or accel never turns into a finite bogus factor.
        assert!(effective_lat_accel_factor(f64::NAN, 3.2, Mode::Existing, true).is_nan());
        assert_eq!(
            effective_lat_accel_factor(2.1, f64::NAN, Mode::Integrated, true),
            2.1
        );
    }

    #[test]
    fn published_display_factor_moves_below_the_ramp_without_changing_the_applied_factor() {
        // Below 2.0 m/s² the applied factor stays at the base, the display factor rises with the
        // desired lateral acceleration from the base (straight) toward the corner cap.
        let base = 2.1;
        let applied = effective_lat_accel_factor(base, 1.0, Mode::Existing, true);
        assert_eq!(applied, base);
        let straight = crate::high_torque_laf::display_factor(base, 0.0);
        let gentle = crate::high_torque_laf::display_factor(base, 1.0);
        let corner = crate::high_torque_laf::display_factor(base, 3.201);
        assert_eq!(straight, base);
        assert!(gentle > straight && corner > gentle);
        assert!((corner - base * crate::high_torque_laf::MAX_SCALE).abs() < 1e-12);
        // Non-finite desired accel keeps the base display factor.
        assert_eq!(crate::high_torque_laf::display_factor(base, f64::NAN), base);
    }

    #[test]
    fn mode_zero_and_one_keep_the_feedforward_and_mode_two_caps_it_at_085() {
        // Feedforward 1.2 alone fills the rail: mode 2 cuts it to 0.85 and
        // leaves 0.15 for P/I, mode 0 and mode 1 leave it at 1.2 (clipped to
        // the rail only by the PID's own output clip).
        for mode in [Mode::Off, Mode::Existing] {
            let mut p = pid();
            let (output, frozen) = frame(mode, &mut p, 0.1, 1.2);
            assert_eq!(output, 1.0, "{mode:?}");
            assert!(!frozen, "{mode:?}");
        }
        let mut p = pid();
        let (output, frozen) = frame(Mode::Integrated, &mut p, 0.1, 1.2);
        assert!(!frozen);
        // f = 0.85, p = 0.1, i = 0.1 * 0.5 * 0.01 = 0.0005 → 0.9505.
        assert!((output - 0.9505).abs() < 1e-9, "{output}");
        assert!(output < 1.0);
        // Below the cap mode 2 is the same as mode 1.
        for mode in [Mode::Existing, Mode::Integrated] {
            let mut p = pid();
            let (output, _) = frame(mode, &mut p, 0.1, 0.5);
            assert!((output - 0.6005).abs() < 1e-9, "{mode:?}: {output}");
        }
    }

    #[test]
    fn mode_one_is_unchanged_and_never_gets_the_extra_integral_freeze() {
        // At saturation the old PID alone clips `i`, but our freeze flag stays
        // false in mode 1, and the output matches the old computation.
        let mut p = pid();
        for _ in 0..100 {
            let (output, frozen) = frame(Mode::Existing, &mut p, 0.5, 0.9);
            assert!(!frozen);
            assert_eq!(output, 1.0);
        }
        // p = 0.5, f = 0.9 → p + f = 1.4 clips to 1.0 and i is clipped to ≤ 0.
        assert!(p.i <= 1e-12, "i = {}", p.i);
        // Mode 0 too: no factor ramp, no cap, no freeze.
        let mut p = pid();
        let (output, frozen) = frame(Mode::Off, &mut p, 0.5, 0.9);
        assert!(!frozen);
        assert_eq!(output, 1.0);
    }

    #[test]
    fn mode_two_freezes_the_integral_at_the_high_rail_in_the_same_direction() {
        // p = 0.05, f = 0.8 → 0.85, so the integral climbs 0.00025 a frame
        // toward the rail; once the candidate would cross 1.0 the frame is
        // frozen and `i` holds where it was.
        let mut p = pid();
        let mut frozen_at = None;
        let mut previous_i = 0.;
        for frame_index in 0..1000 {
            let (output, frozen) = frame(Mode::Integrated, &mut p, 0.05, 0.8);
            assert!(output <= 1.0);
            if frozen {
                frozen_at = Some(frame_index);
                assert_eq!(p.i, previous_i, "frozen frame changed i");
                break;
            }
            previous_i = p.i;
        }
        let frozen_at = frozen_at.expect("reached the rail");
        // 0.15 / 0.00025 = 600 frames to the rail.
        assert!((590..=601).contains(&frozen_at), "{frozen_at}");
        // Held frozen: further same-direction frames leave `i` exactly as is,
        // and the output stays one integral step under the rail.
        let held = p.i;
        for _ in 0..50 {
            let (output, frozen) = frame(Mode::Integrated, &mut p, 0.05, 0.8);
            assert!(frozen);
            assert_eq!(p.i, held);
            assert!(output < 1.0, "{output}");
            assert!((output - (0.85 + held)).abs() < 1e-12, "{output}");
        }
        assert!(held > 0.14 && held < 0.15, "i = {held}");
    }

    #[test]
    fn mode_two_lets_the_integral_return_when_the_error_turns_the_other_way() {
        // Build the frozen state at the high rail first.
        let mut p = pid();
        loop {
            let (_, frozen) = frame(Mode::Integrated, &mut p, 0.05, 0.8);
            if frozen {
                break;
            }
        }
        let held = p.i;
        assert!(held > 0.14, "i = {held}");
        // Error turns negative: the candidate falls under the rail, the frame
        // is not frozen and the integral comes back down.
        let mut last = held;
        let mut returned = false;
        for _ in 0..2000 {
            let (output, frozen) = frame(Mode::Integrated, &mut p, -0.05, 0.8);
            assert!(!frozen);
            assert!(p.i <= last + 1e-12, "i rose: {} > {last}", p.i);
            assert!(output < 1.0);
            if p.i < held - 0.01 {
                returned = true;
            }
            last = p.i;
            if p.i < 0. {
                break;
            }
        }
        assert!(returned, "i never came back: {last}");
        assert!(last < 0., "i = {last}");
    }

    #[test]
    fn mode_two_freezes_the_low_rail_too_and_allows_the_way_back() {
        let mut p = pid();
        let mut frozen = false;
        for _ in 0..1000 {
            let (output, freeze) = frame(Mode::Integrated, &mut p, -0.05, -0.8);
            assert!(output >= -1.0);
            if freeze {
                frozen = true;
                break;
            }
        }
        assert!(frozen, "never froze at the low rail");
        let held = p.i;
        assert!(held < -0.14, "i = {held}");
        // Same direction stays frozen and one step under the rail.
        let (output, freeze) = frame(Mode::Integrated, &mut p, -0.05, -0.8);
        assert!(freeze);
        assert_eq!(p.i, held);
        assert!(output > -1.0, "{output}");
        assert!((output - (-0.85 + held)).abs() < 1e-12, "{output}");
        // Opposite error is allowed to bring the integral back.
        let (_, freeze) = frame(Mode::Integrated, &mut p, 0.05, -0.8);
        assert!(!freeze);
        assert!(p.i > held, "i = {}", p.i);
    }
}
