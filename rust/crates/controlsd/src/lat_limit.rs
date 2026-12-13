//! The `K9LatLimitUp` switch (`openpilot/selfdrive/carrot_settings.json`, 실험중
//! menu): 1 uses the carrot-dev curvature limits in `control_policy::drive`, 0
//! keeps the EU-guideline ones. Mirrors `carrot-wip`'s
//! `drive_helpers.LatLimitUp`.
//!
//! The key is read at 1 Hz (every 100th control frame), never per frame: a
//! params read is a filesystem round trip, and a limit that moves once a second
//! is what the setting promises. Turning it on applies at the next read;
//! turning it off waits until the command already in hand fits the normal
//! limits, so the limit never drops under a command that is outside it. That
//! condition avoids a sudden limit cut; how the car itself moves through the
//! moment (speed, roll, the control loop behind the command) is not something it
//! verifies, and the raised mode is not vehicle-validated.
//!
//! A key that is not in `openpilot/common/params_keys.h` is `Error::UnknownKey`
//! from `params`, and an unreadable value is not a reason to fail a control
//! frame: both read as 0 (off), like the Python original's `read_lat_limit_up`.

use crate::{parameters::Parameters, Error};
use openpilot_control_policy::drive;

/// `K9LatLimitUp`: 0 off (normal limits), 1 on (carrot-dev limits).
const KEY: &str = "K9LatLimitUp";
/// Control frames between params reads (1 Hz at 100 Hz control).
const READ_EVERY: u64 = 100;

/// Whether the current command already fits the normal limits: clipping it
/// with the normal limits leaves it where it is.
fn fits_normal(speed: f64, curvature: f64, roll: f64) -> Result<bool, Error> {
    let (clipped, _) = drive::clip_curvature(speed, curvature, curvature, roll, false)?;
    Ok(clipped == curvature)
}

pub struct LatLimitUp {
    /// Control frames seen, for the 1 Hz read.
    frame: u64,
    /// The value the last read found.
    requested: bool,
    /// What the clamp uses now; a request to turn off waits for `fits_normal`.
    active: bool,
}

impl LatLimitUp {
    pub fn new(params: &mut impl Parameters) -> Self {
        let requested = read(params);
        Self {
            frame: 0,
            requested,
            active: requested,
        }
    }

    /// The limits to clamp this frame with.
    pub fn step(
        &mut self,
        params: &mut impl Parameters,
        speed: f64,
        curvature: f64,
        roll: f64,
    ) -> Result<bool, Error> {
        self.frame += 1;
        if self.frame.is_multiple_of(READ_EVERY) {
            self.requested = read(params);
        }
        if self.requested {
            self.active = true;
        } else if self.active && fits_normal(speed, curvature, roll)? {
            self.active = false;
        }
        Ok(self.active)
    }
}

/// `K9LatLimitUp` == 1. A missing, unregistered or unreadable key is off.
fn read(params: &mut impl Parameters) -> bool {
    matches!(params.integer_or(KEY, 0), Ok(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A params store with one stored integer, and optionally the registry
    /// error an unregistered key gives.
    struct FakeParams {
        value: Option<i32>,
        unknown_key: bool,
    }
    impl FakeParams {
        fn with(value: i32) -> Self {
            Self {
                value: Some(value),
                unknown_key: false,
            }
        }
        fn unset() -> Self {
            Self {
                value: None,
                unknown_key: false,
            }
        }
        fn unregistered() -> Self {
            Self {
                value: None,
                unknown_key: true,
            }
        }
    }
    impl Parameters for FakeParams {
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
        fn put_integer(&mut self, _: &'static str, value: i32) -> Result<(), Error> {
            self.value = Some(value);
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }

    #[test]
    fn the_key_is_registered_and_unset_reads_as_off() {
        // A key that is not in `openpilot/common/params_keys.h` is
        // `Error::UnknownKey` from `params`, and the switch must read it as off
        // rather than failing the control frame.
        assert!(openpilot_params::metadata(KEY).is_some());
        let mut switch = LatLimitUp::new(&mut FakeParams::unset());
        assert!(!switch.step(&mut FakeParams::unset(), 20., 0., 0.).unwrap());
        let mut switch = LatLimitUp::new(&mut FakeParams::unregistered());
        assert!(!switch
            .step(&mut FakeParams::unregistered(), 20., 0., 0.)
            .unwrap());
    }

    #[test]
    fn on_applies_within_one_second() {
        let mut params = FakeParams::unset();
        let mut switch = LatLimitUp::new(&mut params);
        // Frames 1..99 keep the value found at start-up; the read is on 100.
        for frame in 1..READ_EVERY {
            if frame == 50 {
                params.value = Some(1);
            }
            assert!(!switch.step(&mut params, 20., 0., 0.).unwrap());
        }
        assert!(switch.step(&mut params, 20., 0., 0.).unwrap());
    }

    #[test]
    fn off_waits_until_the_command_fits_the_normal_limits() {
        // 20 m/s: the normal 4.5 m/s² allows 0.01125 1/m, the up limit 0.01625.
        let mut params = FakeParams::with(1);
        let mut switch = LatLimitUp::new(&mut params);
        assert!(switch.step(&mut params, 20., 0.015, 0.).unwrap());
        params.value = Some(0);
        for _ in 2..READ_EVERY {
            assert!(switch.step(&mut params, 20., 0.015, 0.).unwrap());
        }
        // Frame 100 reads 0, but the command is still outside the normal
        // limits, so the up limits stay in force.
        assert!(switch.step(&mut params, 20., 0.015, 0.).unwrap());
        // Once the command fits the normal limits the switch releases.
        assert!(!switch.step(&mut params, 20., 0.011, 0.).unwrap());
        assert!(!switch.step(&mut params, 20., 0.011, 0.).unwrap());
    }

    #[test]
    fn turning_off_inside_the_normal_limits_releases_after_the_read() {
        let mut params = FakeParams::with(1);
        let mut switch = LatLimitUp::new(&mut params);
        assert!(switch.step(&mut params, 20., 0.005, 0.).unwrap());
        params.value = Some(0);
        for _ in 2..READ_EVERY {
            assert!(switch.step(&mut params, 20., 0.005, 0.).unwrap());
        }
        assert!(!switch.step(&mut params, 20., 0.005, 0.).unwrap());
    }
}
