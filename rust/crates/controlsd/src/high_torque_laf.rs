//! The `K9HighTorqueNonlinearLaf` switch (`openpilot/selfdrive/carrot_settings.json`,
//! 실험중 menu): 1 raises the lateral torque model's effective acceleration
//! factor smoothly above 2.0 m/s² of desired lateral acceleration, 0 keeps the
//! single linear factor.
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
//! so the scale has no step when a curve enters or leaves the band. The key is
//! read with the other torque parameters every 10 frames (10 Hz); a missing,
//! unregistered or unreadable key reads as off. `torqued` learns its live LAF
//! from the car's CAN output torque and measured lateral acceleration, not from
//! the controller's factor, so the learner's input is not changed by the switch.
//! Not vehicle-validated.

use crate::parameters::Parameters;

/// `K9HighTorqueNonlinearLaf`: 0 off (linear factor), 1 on (high-torque ramp).
pub const KEY: &str = "K9HighTorqueNonlinearLaf";
/// Desired lateral acceleration (m/s²) where the ramp starts; at or below
/// this the scale is exactly 1.
pub const START_ACCEL: f64 = 2.0;
/// Desired lateral acceleration (m/s²) where the ramp reaches its cap.
pub const FULL_ACCEL: f64 = 3.2;
/// Effective factor multiplier at and above `FULL_ACCEL` (LAF 2.1 -> ~2.84).
pub const MAX_SCALE: f64 = 1.35;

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
pub fn effective_factor(factor: f64, desired_lateral_accel: f64, on: bool) -> f64 {
    if on {
        factor * scale(desired_lateral_accel)
    } else {
        factor
    }
}

/// `K9HighTorqueNonlinearLaf` == 1. A missing, unregistered or unreadable key
/// is off, like the other switches.
pub fn read(params: &mut impl Parameters) -> bool {
    matches!(params.integer_or(KEY, 0), Ok(1))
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
        assert_eq!(effective_factor(2.083, 3.2, false), 2.083);
        assert_eq!(effective_factor(2.083, 2.0, true), 2.083);
    }

    #[test]
    fn on_ramps_smoothly_to_the_cap_and_holds_it() {
        assert!((scale(2.6) - 1.175).abs() < 1e-12);
        assert!((scale(3.2) - MAX_SCALE).abs() < 1e-12);
        assert!((scale(4.5) - MAX_SCALE).abs() < 1e-12);
        assert!((scale(-3.2) - MAX_SCALE).abs() < 1e-12);
        // LAF 2.1 at the cap is the ~2.84 the setting describes.
        assert!((effective_factor(2.1, 3.2, true) - 2.835).abs() < 1e-12);
        let mut previous = 1.;
        for step in 0..=120 {
            let accel = 2.0 + 1.2 * f64::from(step) / 120.;
            let value = scale(accel);
            assert!(
                value >= previous,
                "not monotonic at {accel}: {value} < {previous}"
            );
            assert!(value <= MAX_SCALE);
            previous = value;
        }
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
    fn the_key_is_registered_and_reads_only_one_as_on() {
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
        let mut on = Fake {
            value: Some(1),
            unknown_key: false,
        };
        let mut off = Fake {
            value: Some(0),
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
        assert!(read(&mut on));
        assert!(!read(&mut off));
        assert!(!read(&mut unset));
        assert!(!read(&mut unregistered));
    }
}
