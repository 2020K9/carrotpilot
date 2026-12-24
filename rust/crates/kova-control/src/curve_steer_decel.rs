//! kova_curvefix_1223: the curve speed cap may slow down as hard as the camera
//! one (`CURVE_STEER_DECEL_MPS2`, -1.2 m/s²) instead of the cruise limit
//! (A_CRUISE_MIN, -0.5), only in a bend the car would take over the steering
//! limit at its speed now.
//!
//! The bend: the model path the curve slowdown reads
//! (`curve_slowdown.model_path_curvatures` — the same points 6 s or 180 m
//! ahead and the same three point median) has a curvature whose lateral
//! acceleration at the speed now is past `STEER_LIMIT_FRACTION` of the bound
//! controls clips the desired curvature to on that side (`drive_helpers.
//! clip_curvature`: `MAX_LATERAL_ACCEL_NO_ROLL + roll * g` for a curvature to
//! the right (+), `-MAX_LATERAL_ACCEL_NO_ROLL + roll * g` to the left, roll =
//! vehicleParameters.roll, + with the right side down).
//!
//! Ported from `openpilot/kovapilot/longitudinal/curve_slowdown.py`
//! (`model_path_curvatures`) and `longitudinal/curve_steer_decel.py`.

use crate::curve::model_path_curvatures;

/// A bend over this part of the steering (lateral acceleration) limit at the
/// speed now.
pub const STEER_LIMIT_FRACTION: f64 = 0.9;
/// `A_SPEED_CAP_MIN`: the camera's deceleration ceiling (m/s², positive magnitude).
pub const CURVE_STEER_DECEL_MPS2: f64 = 1.2;
/// `drive_helpers.MAX_LATERAL_ACCEL_NO_ROLL`.
pub const MAX_LATERAL_ACCEL_NO_ROLL: f64 = 3.0;
/// `common.constants.ACCELERATION_DUE_TO_GRAVITY`.
pub const ACCELERATION_DUE_TO_GRAVITY: f64 = 9.81;

/// The lateral acceleration bounds (m/s², + to the right) controls clips the
/// desired curvature to, as `drive_helpers.clip_curvature`.
pub fn lateral_accel_limits(roll: f64) -> (f64, f64) {
    let roll_compensation = roll * ACCELERATION_DUE_TO_GRAVITY;
    (
        -MAX_LATERAL_ACCEL_NO_ROLL + roll_compensation,
        MAX_LATERAL_ACCEL_NO_ROLL + roll_compensation,
    )
}

/// True if a path curvature (1/m, + to the right) at `v_ego` is past
/// `STEER_LIMIT_FRACTION` of the bound of its side.
pub fn path_over_steer_limit(curvatures: &[f64], v_ego: f64, roll: f64) -> bool {
    if !(v_ego.is_finite() && roll.is_finite()) {
        return false;
    }
    let (min_lat_accel, max_lat_accel) = lateral_accel_limits(roll);
    let v2 = v_ego * v_ego;
    curvatures.iter().any(|&curvature| {
        v2 * curvature > STEER_LIMIT_FRACTION * max_lat_accel
            || v2 * curvature < STEER_LIMIT_FRACTION * min_lat_accel
    })
}

/// The bend of the frame's model path is one the car would take over the
/// steering limit at `v_ego` (the model message is assumed present and valid,
/// and no lane change is active — the caller's `all_checks`/`lane_change`).
#[allow(clippy::too_many_arguments)]
pub fn curve_over_steer_limit(
    times_s: &[f64],
    x_m: &[f64],
    y_m: &[f64],
    model_speeds_mps: &[f64],
    yaw_radps: &[f64],
    v_ego: f64,
    roll: f64,
) -> bool {
    let curvatures = model_path_curvatures(times_s, x_m, y_m, model_speeds_mps, yaw_radps);
    path_over_steer_limit(&curvatures, v_ego, roll)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path on a circle of radius `radius` m (+ right) at `speed` m/s on the
    /// 20-point model time grid.
    fn circle(radius: f64, speed: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
        let n = 20;
        let time: Vec<f64> = (0..n).map(|i| i as f64 * 0.2).collect();
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut v = Vec::new();
        let mut yaw = Vec::new();
        for &t in &time {
            let theta = speed * t / radius;
            x.push(radius * theta.sin());
            y.push(radius * (1. - theta.cos()));
            v.push(speed);
            yaw.push(speed / radius);
        }
        (time, x, y, v, yaw)
    }

    #[test]
    fn the_path_curvatures_are_the_signed_median_of_three() {
        let (time, x, y, v, yaw) = circle(100., 20.);
        let curvatures = model_path_curvatures(&time, &x, &y, &v, &yaw);
        assert!(!curvatures.is_empty());
        for c in &curvatures {
            assert!((c - 0.01).abs() < 1e-9, "{c}");
        }
        // A left bend is negative.
        let (time, x, y, v, yaw) = circle(-100., 20.);
        let left = model_path_curvatures(&time, &x, &y, &v, &yaw);
        assert!(left.iter().all(|c| (*c + 0.01).abs() < 1e-9));
        // Mismatched list lengths give nothing.
        assert!(model_path_curvatures(&time, &x, &y, &v, &yaw[..3]).is_empty());
    }

    #[test]
    fn only_a_bend_past_ninety_percent_of_the_steering_limit_counts() {
        // 110 km/h, 400 m bend: lateral 2.33 m/s² < 0.9 * 3.0 = 2.7 → not over.
        let v = 110. / 3.6;
        let (time, x, y, vv, yaw) = circle(400., v);
        let curvatures = model_path_curvatures(&time, &x, &y, &vv, &yaw);
        assert!(!path_over_steer_limit(&curvatures, v, 0.0));
        assert!(!curve_over_steer_limit(&time, &x, &y, &vv, &yaw, v, 0.0));
        // 110 km/h, 300 m bend: 3.11 m/s² > 2.7 → over.
        let (time, x, y, vv, yaw) = circle(300., v);
        assert!(curve_over_steer_limit(&time, &x, &y, &vv, &yaw, v, 0.0));
        // A positive roll (right side down) raises the right bound and lowers the left.
        let (min_lat, max_lat) = lateral_accel_limits(0.02);
        assert!(max_lat > 3.0 && min_lat > -3.0 && min_lat < -2.5, "{min_lat} {max_lat}");
        assert!(path_over_steer_limit(&[0.01], 20., f64::NAN) == false);
        assert!(path_over_steer_limit(&[0.01], 20., 0.02));
        // Straight: nothing.
        assert!(!path_over_steer_limit(&[], v, 0.0));
        assert!(!path_over_steer_limit(&[0.0], v, 0.0));
    }
}
