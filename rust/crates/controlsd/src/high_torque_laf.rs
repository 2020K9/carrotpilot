//! The `K9HighTorqueNonlinearLaf` switch (`openpilot/selfdrive/carrot_settings.json`,
//! 실험중 menu), three levels:
//!   * `0` off: the single linear acceleration factor, no feedforward cap and
//!     no integral freeze;
//!   * `1` existing: raises the lateral torque model's effective acceleration
//!     factor smoothly above 2.0 m/s² of desired lateral acceleration;
//!   * `2` integrated: the mode 1 ramp plus a feedforward cap of `±0.85` and a
//!     same-direction integral freeze while the PID output sits at the ±1
//!     (409) torque rail.
//!
//! The torque model divides lateral acceleration by the factor (`factor`, the
//! live LAF ~2.08 on K9) to turn it into feedforward torque. On the 12-25 night
//! drives the car answered 30-45% more lateral acceleration at the top of the
//! torque range than that line predicts (3.1-3.5 m/s² at the 409 rail), so the
//! model FF and the PID ran into the rail early and the P term had no room
//! left. Raising the factor by up to 1.35x in that band lowers the FF and the
//! P error (both divide by the same factor) so the rail is reached closer to
//! where the car actually runs out. At or below 2.0 m/s² the scale is exactly
//! 1, so normal driving is unchanged.
//!
//! The ramp is a smoothstep between 2.0 and 3.2 m/s² (zero slope at both ends),
//! so the scale has no step when a curve enters or leaves the band. In mode 2
//! the feedforward (normalized to the ±1 torque command, 1.0 = 409) is clipped
//! to ±`FF_CAP` (0.85) so at most 85% of the rail is spent on the model's
//! prediction and the remaining room stays with the P/I correction; and while
//! the PID's candidate output would reach the rail in the direction of the
//! error, the integral (I) accumulation is frozen (an error of the opposite
//! sign still lets the integrator unwind). Mode 1 leaves both of those to the
//! existing PID (no cap, no extra freeze) so it stays exactly what it was.
//! The key is read with the other torque parameters every 10 frames (10 Hz);
//! a missing, unregistered, unreadable or unknown value reads as off.
//! `torqued` learns its live LAF from the car's CAN output torque and measured
//! lateral acceleration, not from the controller's factor, so the learner's
//! input is not changed by the switch. Not vehicle-validated.

use crate::parameters::Parameters;

/// `K9HighTorqueNonlinearLaf`: 0 off, 1 existing ramp, 2 integrated (ramp +
/// feedforward cap + saturation integral freeze).
pub const KEY: &str = "K9HighTorqueNonlinearLaf";
/// Desired lateral acceleration (m/s²) where the ramp starts; at or below
/// this the scale is exactly 1.
pub const START_ACCEL: f64 = 2.0;
/// Desired lateral acceleration (m/s²) where the ramp reaches its cap.
pub const FULL_ACCEL: f64 = 3.2;
/// Effective factor multiplier at and above `FULL_ACCEL` (LAF 2.1 -> ~2.84).
pub const MAX_SCALE: f64 = 1.35;
/// Mode 2: largest magnitude of the feedforward (unit of the ±1 torque rail,
/// where 1.0 is the 409 command). Leaves the rest of the rail for P/I.
pub const FF_CAP: f64 = 0.85;

/// The three levels of the `K9HighTorqueNonlinearLaf` switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// `0`: the linear factor, no cap, no integral freeze.
    #[default]
    Off,
    /// `1`: the nonlinear high-torque factor ramp only.
    Existing,
    /// `2`: the ramp, the ±0.85 feedforward cap and the saturation integral
    /// freeze.
    Integrated,
}

impl Mode {
    /// The stored integer mapped to a mode: `1` existing, `2` integrated, and
    /// anything else (including `0`, a missing key or a corrupt value) off.
    pub const fn from_value(value: i32) -> Self {
        match value {
            1 => Self::Existing,
            2 => Self::Integrated,
            _ => Self::Off,
        }
    }
    /// The stored integer of this mode.
    pub const fn value(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Existing => 1,
            Self::Integrated => 2,
        }
    }
    /// Mode 1 or 2: the nonlinear acceleration-factor ramp applies.
    pub const fn nonlinear(self) -> bool {
        matches!(self, Self::Existing | Self::Integrated)
    }
    /// Mode 2: the feedforward cap and the saturation integral freeze apply.
    pub const fn integrated(self) -> bool {
        matches!(self, Self::Integrated)
    }
}

/// Multiplier of the lateral acceleration factor for a desired lateral
/// acceleration (m/s²): 1.0 at or below `START_ACCEL`, rising smoothly to
/// `MAX_SCALE` at `FULL_ACCEL` and held there. A non-finite input keeps 1.0.
pub fn scale(desired_lateral_accel: f64) -> f64 {
    let magnitude = desired_lateral_accel.abs();
    if !magnitude.is_finite() {
        return 1.;
    }
    let t = ((magnitude - START_ACCEL) / (FULL_ACCEL - START_ACCEL)).clamp(0., 1.);
    let ramp = t * t * (3. - 2. * t);
    1. + (MAX_SCALE - 1.) * ramp
}

/// Effective factor used for both the feedforward and the P error this frame.
/// Modes 1 and 2 apply the ramp; mode 0 keeps the stored factor.
pub fn effective_factor(factor: f64, desired_lateral_accel: f64, mode: Mode) -> f64 {
    if mode.nonlinear() {
        factor * scale(desired_lateral_accel)
    } else {
        factor
    }
}

/// Full-range display multiplier for the external HUD's "실시간 토크게인 횡가속"
/// row (2026-12-30: display only - nothing reads this back into control).
/// The control ramp (`scale`) starts at `START_ACCEL` (2.0 m/s²), so below it
/// the applied factor stays at the base value and the HUD number would sit
/// still on straights and gentle curves. The same torque-gain principle is
/// extended over the whole lateral acceleration range for the HUD: 1.0 at
/// 0 m/s² rising linearly to `MAX_SCALE` (1.35) at `FULL_ACCEL` (3.2 m/s²)
/// and held there. At and above `FULL_ACCEL` it equals the control factor
/// (`effective_factor`); below `START_ACCEL` it only moves the display and
/// never touches the torque model. A non-finite accel keeps 1.0.
pub fn display_scale(desired_lateral_accel: f64) -> f64 {
    let magnitude = desired_lateral_accel.abs();
    if !magnitude.is_finite() {
        return 1.;
    }
    let t = (magnitude / FULL_ACCEL).clamp(0., 1.);
    1. + (MAX_SCALE - 1.) * t
}

/// `LateralTorqueState.displayLatAccelFactor`: the full-range torque-gain
/// lateral acceleration factor for the HUD (see `display_scale`). Display
/// only; the factor the torque model divides by is `effective_factor`.
pub fn display_factor(factor: f64, desired_lateral_accel: f64) -> f64 {
    factor * display_scale(desired_lateral_accel)
}

/// Mode 2: the feedforward clipped to ±`FF_CAP` (0.85). Modes 0 and 1, and a
/// non-finite feedforward, are returned untouched.
pub fn cap_feedforward(feedforward: f64, mode: Mode) -> f64 {
    if mode.integrated() && feedforward.is_finite() {
        feedforward.clamp(-FF_CAP, FF_CAP)
    } else {
        feedforward
    }
}

/// Mode 2: true when the PID's candidate output (`p + i + d + f`, before its
/// clip to `[low, high]`) reaches the rail and the error pushes it further the
/// same way, so the integral must not accumulate this frame. An error of the
/// opposite sign is never frozen (the integrator may unwind). Modes 0 and 1
/// never freeze from here, and a non-finite value never does.
pub fn freeze_integral(mode: Mode, candidate_output: f64, error: f64, low: f64, high: f64) -> bool {
    if !mode.integrated() || !candidate_output.is_finite() || !error.is_finite() {
        return false;
    }
    (candidate_output >= high && error > 0.) || (candidate_output <= low && error < 0.)
}

/// The `K9HighTorqueNonlinearLaf` mode. A missing, unregistered, unreadable or
/// unknown value is off, like the other switches.
pub fn read(params: &mut impl Parameters) -> Mode {
    params
        .integer_or(KEY, 0)
        .map(Mode::from_value)
        .unwrap_or(Mode::Off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn off_and_the_flat_band_keep_the_factor_unchanged() {
        for accel in [-2., -1.999, -1., 0., 1., 1.999, 2.] {
            assert_eq!(scale(accel), 1., "accel {accel}");
        }
        assert_eq!(effective_factor(2.083, 3.2, Mode::Off), 2.083);
        assert_eq!(effective_factor(2.083, 2.0, Mode::Existing), 2.083);
        assert_eq!(effective_factor(2.083, 2.0, Mode::Integrated), 2.083);
    }

    #[test]
    fn the_ramp_applies_to_both_existing_and_integrated_modes() {
        assert!((scale(2.6) - 1.175).abs() < 1e-12);
        assert!((scale(3.2) - MAX_SCALE).abs() < 1e-12);
        assert!((scale(4.5) - MAX_SCALE).abs() < 1e-12);
        assert!((scale(-3.2) - MAX_SCALE).abs() < 1e-12);
        // LAF 2.1 at the cap is the ~2.84 the setting describes.
        assert!((effective_factor(2.1, 3.2, Mode::Existing) - 2.835).abs() < 1e-12);
        assert_eq!(
            effective_factor(2.083, 2.6, Mode::Existing),
            effective_factor(2.083, 2.6, Mode::Integrated)
        );
        assert!(effective_factor(2.083, 2.6, Mode::Integrated) > 2.083);
    }

    #[test]
    fn the_ramp_is_continuous_at_both_ends() {
        let enter = scale(2.01) - 1.;
        let leave = MAX_SCALE - scale(3.19);
        assert!(enter >= 0. && enter < 2e-4, "enter step {enter}");
        assert!(leave >= 0. && leave < 2e-4, "leave step {leave}");
    }

    #[test]
    fn a_non_finite_accel_keeps_the_factor() {
        assert_eq!(scale(f64::NAN), 1.);
        assert_eq!(scale(f64::INFINITY), 1.);
        assert_eq!(scale(f64::NEG_INFINITY), 1.);
    }

    #[test]
    fn display_curve_moves_over_the_whole_range_and_meets_the_control_factor_at_the_cap() {
        // Straight line: the base factor (the curve starts at 1.0).
        assert_eq!(display_scale(0.), 1.);
        assert_eq!(display_factor(2.1, 0.), 2.1);
        // Gentle curve / corner: the display factor moves although the control factor is flat.
        assert!((display_scale(0.8) - 1.0875).abs() < 1e-12); // 0.8 / 3.2 = 0.25 -> 1 + 0.35 * 0.25
        let gentle = display_factor(2.1, 0.5);
        let medium = display_factor(2.1, 1.5);
        let corner = display_factor(2.1, 2.6);
        assert!(2.1 < gentle && gentle < medium && medium < corner, "{gentle} {medium} {corner}");
        assert_eq!(effective_factor(2.1, 0.5, Mode::Existing), 2.1);
        assert_eq!(effective_factor(2.1, 1.5, Mode::Integrated), 2.1);
        // At and above FULL_ACCEL the display equals the applied control factor (1.35x).
        assert_eq!(display_scale(3.2), MAX_SCALE);
        assert_eq!(display_scale(4.5), MAX_SCALE);
        assert_eq!(display_scale(-3.2), MAX_SCALE);
        assert!((display_factor(2.1, 3.2) - effective_factor(2.1, 3.2, Mode::Existing)).abs() < 1e-12);
        assert!((display_factor(2.5, -4.0) - effective_factor(2.5, -4.0, Mode::Integrated)).abs() < 1e-12);
        // Non-finite accel keeps the base.
        assert_eq!(display_scale(f64::NAN), 1.);
        assert_eq!(display_scale(f64::INFINITY), 1.);
        assert_eq!(display_scale(f64::NEG_INFINITY), 1.);
        assert!(display_factor(f64::NAN, 1.0).is_nan());
    }

    #[test]
    fn only_the_integrated_mode_caps_the_feedforward_at_085() {
        assert_eq!(cap_feedforward(1.2, Mode::Integrated), FF_CAP);
        assert_eq!(cap_feedforward(-1.2, Mode::Integrated), -FF_CAP);
        assert_eq!(cap_feedforward(1.0, Mode::Integrated), FF_CAP);
        assert_eq!(cap_feedforward(0.6, Mode::Integrated), 0.6);
        assert_eq!(cap_feedforward(-0.85, Mode::Integrated), -FF_CAP);
        // Modes 0 and 1 leave the feedforward as it was.
        assert_eq!(cap_feedforward(1.2, Mode::Off), 1.2);
        assert_eq!(cap_feedforward(1.2, Mode::Existing), 1.2);
        assert_eq!(cap_feedforward(-1.2, Mode::Existing), -1.2);
        // A non-finite feedforward passes through untouched.
        assert!(cap_feedforward(f64::NAN, Mode::Integrated).is_nan());
    }

    #[test]
    fn mode_two_freezes_the_integral_only_toward_the_saturated_rail() {
        // High rail (409) reached with a positive error: freeze.
        assert!(freeze_integral(Mode::Integrated, 1.0, 0.2, -1., 1.));
        assert!(freeze_integral(Mode::Integrated, 1.3, 0.2, -1., 1.));
        // Positive error but the output is not at the rail yet: integrate.
        assert!(!freeze_integral(Mode::Integrated, 0.99, 0.2, -1., 1.));
        // At the high rail with an opposite (negative) error: the integral may
        // come back down.
        assert!(!freeze_integral(Mode::Integrated, 1.0, -0.1, -1., 1.));
        // Low rail (-409) reached with a negative error: freeze.
        assert!(freeze_integral(Mode::Integrated, -1.0, -0.2, -1., 1.));
        assert!(freeze_integral(Mode::Integrated, -1.4, -0.2, -1., 1.));
        // Low rail with a positive error: the integral may return.
        assert!(!freeze_integral(Mode::Integrated, -1.0, 0.1, -1., 1.));
        // Not at the rail, no freeze.
        assert!(!freeze_integral(Mode::Integrated, 0.0, -0.2, -1., 1.));
        // Modes 0 and 1 never add a freeze of their own.
        for mode in [Mode::Off, Mode::Existing] {
            assert!(!freeze_integral(mode, 1.2, 0.2, -1., 1.), "{mode:?}");
            assert!(!freeze_integral(mode, -1.2, -0.2, -1., 1.), "{mode:?}");
        }
        // A non-finite candidate or error never freezes.
        assert!(!freeze_integral(Mode::Integrated, f64::NAN, 0.2, -1., 1.));
        assert!(!freeze_integral(Mode::Integrated, 1.2, f64::NAN, -1., 1.));
    }

    #[test]
    fn the_mode_maps_zero_one_two_and_anything_else_is_off() {
        assert_eq!(Mode::from_value(0), Mode::Off);
        assert_eq!(Mode::from_value(1), Mode::Existing);
        assert_eq!(Mode::from_value(2), Mode::Integrated);
        assert_eq!(Mode::from_value(3), Mode::Off);
        assert_eq!(Mode::from_value(-1), Mode::Off);
        assert_eq!(Mode::default(), Mode::Off);
        assert_eq!(Mode::Off.value(), 0);
        assert_eq!(Mode::Existing.value(), 1);
        assert_eq!(Mode::Integrated.value(), 2);
        assert!(!Mode::Off.nonlinear() && !Mode::Off.integrated());
        assert!(Mode::Existing.nonlinear() && !Mode::Existing.integrated());
        assert!(Mode::Integrated.nonlinear() && Mode::Integrated.integrated());
    }

    #[test]
    fn the_key_is_registered_and_reads_the_three_levels() {
        assert!(openpilot_params::metadata(KEY).is_some());
        struct Fake {
            value: Option<i32>,
            unknown_key: bool,
        }
        impl Parameters for Fake {
            fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
                Ok(self.value.unwrap_or(0))
            }
            fn integer_or(&mut self, key: &'static str, default: i32) -> Result<i32, Error> {
                assert_eq!(key, KEY);
                if self.unknown_key {
                    return Err(openpilot_params::Error::UnknownKey(key.to_owned()).into());
                }
                Ok(self.value.unwrap_or(default))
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
        let mut existing = Fake {
            value: Some(1),
            unknown_key: false,
        };
        let mut integrated = Fake {
            value: Some(2),
            unknown_key: false,
        };
        let mut off = Fake {
            value: Some(0),
            unknown_key: false,
        };
        let mut unknown = Fake {
            value: Some(7),
            unknown_key: false,
        };
        let mut unset = Fake {
            value: None,
            unknown_key: false,
        };
        let mut unregistered = Fake {
            value: None,
            unknown_key: true,
        };
        assert_eq!(read(&mut existing), Mode::Existing);
        assert_eq!(read(&mut integrated), Mode::Integrated);
        assert_eq!(read(&mut off), Mode::Off);
        assert_eq!(read(&mut unknown), Mode::Off);
        assert_eq!(read(&mut unset), Mode::Off);
        assert_eq!(read(&mut unregistered), Mode::Off);
    }
}
