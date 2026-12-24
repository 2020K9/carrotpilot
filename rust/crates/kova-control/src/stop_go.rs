//! Hyundai / Kia CAN-FD stop and go with openpilot longitudinal
//! (kova_stopgo2_1223), ported from
//! `openpilot/kovapilot/longitudinal/stop_go.py`.
//!
//! 1. The stopping state's output (`StopHold`): `min(target, 0)` until the car
//!    has stood `STOP_ZERO_NS`, then 0 (with the stop request on). If the
//!    wheels roll while held at 0 (or on an uphill) it goes to `stop_accel`
//!    for the rest of the stop. An uphill seen before that keeps the stock
//!    behaviour.
//! 2. The go cap's constants and thresholds (`GO_CAP_ACCEL`, `GO_CAP_NS`,
//!    `GO_CAP_ROLL_SPEED`, `uphill`, `rolling_back`), applied by
//!    `launch.LaunchProfile` when `go_cap` is on.
//!
//! Only Hyundai / Kia CAN-FD with openpilot longitudinal (`stop_go_available`);
//! other cars are byte-identical. The K9 (CAN-FD, openpilot longitudinal)
//! meets that condition.

/// `HyundaiFlags.CANFD` (opendbc values.py).
pub const HYUNDAI_CANFD_FLAG: u32 = 1 << 13;
/// `standstill_hold.HOLD_MIN_PITCH_DEG`: the calibrated pitch (degrees, nose
/// up above 0) that counts as an uphill.
pub const HOLD_MIN_PITCH_DEG: f64 = 1.5;
/// `standstill_hold.REGRAB_BACK_SPEED`: m/s backwards that counts as rolling back.
pub const REGRAB_BACK_SPEED: f64 = 0.05;

/// Standing this long, the stopping state's request is 0 (stop request on).
pub const STOP_ZERO_NS: i64 = 200_000_000;
/// 2: m/s² at most after the stop request ends until the wheels roll.
pub const GO_CAP_ACCEL: f64 = 0.3;
/// 2: m/s, the wheels roll (0.4 km/h).
pub const GO_CAP_ROLL_SPEED: f64 = 0.4 / 3.6;
/// 2: the cap ends after this long at the latest, at once.
pub const GO_CAP_NS: i64 = 1_500_000_000;

/// Hyundai / Kia CAN-FD with openpilot longitudinal (the standstill hold's
/// condition without its angle-steering flag).
pub fn stop_go_available(brand: &str, flags: u32, openpilot_longitudinal: bool) -> bool {
    brand == "hyundai" && flags & HYUNDAI_CANFD_FLAG != 0 && openpilot_longitudinal
}

/// The standstill hold's uphill: the calibrated pitch at `HOLD_MIN_PITCH_DEG`
/// or more; unknown (NaN) is not.
pub fn uphill(pitch: f64) -> bool {
    pitch.is_finite() && pitch >= HOLD_MIN_PITCH_DEG
}

/// The standstill hold's rolling back: faster than `REGRAB_BACK_SPEED`.
pub fn rolling_back(rolling_backward: bool, v_ego: f64) -> bool {
    rolling_backward && v_ego > REGRAB_BACK_SPEED
}

/// 1 for one long control: the stopping state's output (`StopHold.update`).
#[derive(Clone, Debug)]
pub struct StopHold {
    available: bool,
    dt: f64,
    standing_frames: Option<i64>,
    zero: bool,
    rolled: bool,
    uphill: bool,
}

impl StopHold {
    pub fn new(available: bool, dt: f64) -> Self {
        Self {
            available,
            dt,
            standing_frames: None,
            zero: false,
            rolled: false,
            uphill: false,
        }
    }

    pub fn reset(&mut self) {
        self.standing_frames = None;
        self.zero = false;
        self.rolled = false;
        self.uphill = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        stopping: bool,
        standstill: bool,
        rolling_backward: bool,
        v_ego: f64,
        a_target: f64,
        output: f64,
        stop_accel: f64,
        pitch: f64,
    ) -> f64 {
        if !self.available {
            return output;
        }
        if !stopping {
            self.reset();
            return output;
        }
        if self.zero && !self.rolled && (!standstill || rolling_back(rolling_backward, v_ego) || uphill(pitch)) {
            self.rolled = true;
        }
        if self.rolled {
            return stop_accel;
        }
        if !self.zero && uphill(pitch) {
            self.uphill = true;
        }
        if self.uphill {
            return output;
        }
        if standstill {
            self.standing_frames = Some(self.standing_frames.map_or(0, |frames| frames + 1));
            if (self.standing_frames.unwrap_or(0) as f64) * self.dt * 1e9 >= (STOP_ZERO_NS - 1) as f64 {
                self.zero = true;
            }
        } else {
            self.standing_frames = None;
        }
        if self.zero {
            0.0
        } else {
            a_target.min(0.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hyundai_can_fd_with_openpilot_longitudinal_is_available() {
        assert!(stop_go_available("hyundai", HYUNDAI_CANFD_FLAG, true));
        assert!(!stop_go_available("hyundai", HYUNDAI_CANFD_FLAG, false));
        assert!(!stop_go_available("hyundai", 0, true));
        assert!(!stop_go_available("toyota", HYUNDAI_CANFD_FLAG, true));
    }

    #[test]
    fn uphill_and_rolling_back_use_the_standstill_hold_thresholds() {
        assert!(uphill(1.5));
        assert!(!uphill(1.49));
        assert!(!uphill(f64::NAN));
        assert!(rolling_back(true, 0.06));
        assert!(!rolling_back(true, 0.04));
        assert!(!rolling_back(false, 0.2));
    }

    #[test]
    fn the_stopping_output_follows_the_plan_and_zeros_after_standing() {
        let mut hold = StopHold::new(true, 0.01);
        // Stronger plan passes, never above 0.
        assert_eq!(hold.update(true, false, false, 1.0, -1.5, -1.2, -2.0, f64::NAN), -1.5);
        assert_eq!(hold.update(true, false, false, 1.0, 0.5, 0.5, -2.0, f64::NAN), 0.0);
        // Standing 0.2 s (21 frames at 10 ms): before that min(target, 0).
        for i in 0..20 {
            let out = hold.update(true, true, false, 0.0, -0.5, -0.4, -2.0, f64::NAN);
            assert!((out - (-0.5)).abs() < 1e-12, "frame {i}: {out}");
        }
        let out = hold.update(true, true, false, 0.0, -0.5, -0.4, -2.0, f64::NAN);
        assert_eq!(out, 0.0);
        // Rolling while held at 0: stop_accel for the rest of the stop.
        assert_eq!(hold.update(true, false, false, 0.1, 0.5, 0.5, -2.0, f64::NAN), -2.0);
        assert_eq!(hold.update(true, true, false, 0.0, 0.5, 0.5, -2.0, f64::NAN), -2.0);
        // Not stopping resets it.
        assert_eq!(hold.update(false, true, false, 0.0, -0.5, -0.4, -2.0, f64::NAN), -0.4);
        assert_eq!(hold.update(true, false, false, 1.0, -0.4, -0.4, -2.0, f64::NAN), -0.4);
    }

    #[test]
    fn an_uphill_keeps_the_stock_ramp() {
        let mut hold = StopHold::new(true, 0.01);
        // Uphill 2° seen while stopping: stock output as it is, even standing.
        assert_eq!(hold.update(true, false, false, 1.0, -0.5, -0.9, -2.0, 2.0), -0.9);
        for _ in 0..30 {
            assert_eq!(hold.update(true, true, false, 0.0, -0.5, -1.2, -2.0, 2.0), -1.2);
        }
    }
}
