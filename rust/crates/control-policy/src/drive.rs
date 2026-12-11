use crate::{
    math::{clip, interp, maximum},
    Error,
};

pub const CONTROL_N: usize = 17;
pub const TIMES: [f64; 33] = [
    0.,
    0.009765625,
    0.0390625,
    0.087890625,
    0.15625,
    0.244140625,
    0.3515625,
    0.478515625,
    0.625,
    0.791015625,
    0.9765625,
    1.181640625,
    1.40625,
    1.650390625,
    1.9140625,
    2.197265625,
    2.5,
    2.822265625,
    3.1640625,
    3.525390625,
    3.90625,
    4.306640625,
    4.7265625,
    5.166015625,
    5.625,
    6.103515625,
    6.6015625,
    7.119140625,
    7.65625,
    8.212890625,
    8.7890625,
    9.384765625,
    10.,
];

pub fn steer_ratio(live: f64, rate: f64, custom: f64) -> f64 {
    let live = maximum(live, 0.1);
    let custom = custom * 0.1;
    if custom.is_finite() && custom > 1. {
        return custom;
    }
    let rate = if !rate.is_finite() || !(30. ..=200.).contains(&rate) {
        100.
    } else {
        rate
    };
    maximum(live * rate * 0.01, 0.1)
}

pub struct Plan<'a> {
    pub psis: &'a [f64],
    pub curvatures: &'a [f64],
    pub distances: &'a [f64],
}
pub fn lag_adjusted(speed: f64, delay: f64, plan: Plan<'_>) -> Result<f64, Error> {
    let zero = [0.; CONTROL_N];
    let plan = if plan.psis.len() != CONTROL_N {
        Plan {
            psis: &zero,
            curvatures: &zero,
            distances: &zero,
        }
    } else {
        plan
    };
    let speed = maximum(1., speed);
    let delay = maximum(0.01, delay);
    let first = *plan
        .curvatures
        .first()
        .ok_or(Error::Contract("empty lateral curvature"))?;
    interp(delay, &TIMES[..CONTROL_N], plan.curvatures)?;
    interp(1.2, &TIMES[..CONTROL_N], plan.curvatures)?;
    let psi = interp(delay, &TIMES[..CONTROL_N], plan.psis)?;
    let distance = maximum(interp(delay, &TIMES[..CONTROL_N], plan.distances)?, 0.001);
    let desired = 2. * (psi / distance) - first;
    let rate = MAX_LATERAL_JERK / speed.powi(2);
    Ok(clip(desired, first - rate * 0.05, first + rate * 0.05))
}

/// The curvature limits `clip_curvature` applies, from EU guidelines and a turn
/// radius smaller than most cars can achieve. These are what a stock drive
/// runs; `K9LatLimitUp` selects `K9_UP_*` instead.
pub const MAX_CURVATURE: f64 = 0.2;
pub const MAX_LATERAL_JERK: f64 = 5.0;
pub const MAX_LATERAL_ACCEL_NO_ROLL: f64 = 3.0;
pub const MAX_LATERAL_ACCEL_NO_ROLL_LOW_SPEED: f64 = 4.5;

/// `K9LatLimitUp` 1 (`carrot-wip`'s `drive_helpers.K9_UP_MAX_*`): the carrot-dev
/// limits. The vehicle's own torque limits and the panda safety limits are
/// unchanged; only this software clamp moves.
pub const K9_UP_MAX_CURVATURE: f64 = 0.4;
pub const K9_UP_MAX_LATERAL_JERK: f64 = 7.0;
pub const K9_UP_MAX_LATERAL_ACCEL_NO_ROLL: f64 = 4.5;
pub const K9_UP_MAX_LATERAL_ACCEL_NO_ROLL_LOW_SPEED: f64 = 6.5;

/// Clip a curvature request to the lateral jerk, lateral acceleration and
/// absolute curvature limits.
///
/// `lat_limit_up` is the `K9LatLimitUp` switch (`controlsd::lat_limit`): 1 uses
/// the carrot-dev limits (jerk 7 m/s³, 6.5 m/s² up to 80 km/h easing to
/// 4.5 m/s² from 120 km/h, ±0.4 1/m), 0 keeps the values above. With 0 the
/// result is exactly what it was before the switch existed.
///
/// Returns the clipped curvature and whether the lateral acceleration or
/// absolute curvature limit moved it. The per-frame jerk rate is applied
/// first and is not reported, as before.
pub fn clip_curvature(
    speed: f64,
    previous: f64,
    new: f64,
    roll: f64,
    lat_limit_up: bool,
) -> Result<(f64, bool), Error> {
    let (jerk, accel_low, accel_high, max_curvature) = if lat_limit_up {
        (
            K9_UP_MAX_LATERAL_JERK,
            K9_UP_MAX_LATERAL_ACCEL_NO_ROLL_LOW_SPEED,
            K9_UP_MAX_LATERAL_ACCEL_NO_ROLL,
            K9_UP_MAX_CURVATURE,
        )
    } else {
        (
            MAX_LATERAL_JERK,
            MAX_LATERAL_ACCEL_NO_ROLL_LOW_SPEED,
            MAX_LATERAL_ACCEL_NO_ROLL,
            MAX_CURVATURE,
        )
    };
    let speed = maximum(speed, 1.);
    let rate = jerk / speed.powi(2);
    let rate_limited = clip(new, previous - rate * 0.01, previous + rate * 0.01);
    let allowed = interp(speed, &[80. / 3.6, 120. / 3.6], &[accel_low, accel_high])?;
    let low = (-allowed + roll * 9.81) / speed.powi(2);
    let high = (allowed + roll * 9.81) / speed.powi(2);
    let accel = clip(rate_limited, low, high);
    let final_value = clip(accel, -max_curvature, max_curvature);
    Ok((final_value, accel != rate_limited || final_value != accel))
}

/// carrot 4e9f9869 laneless curvature smoothing: the baseline 0.10 s above
/// 30 km/h and through real turns, plus gentle damping on straight or mild
/// curvature below 30 km/h where 1/v² turns model action noise into a visible
/// left-right wobble.
pub const LANELESS_CURVATURE_SMOOTH_TAU: f64 = 0.10;
const LANELESS_LOW_SPEED_SMOOTH_EXTRA_TAU: f64 = 0.16;
/// ~11..30 km/h
const LANELESS_LOW_SPEED_SMOOTH_BP: [f64; 2] = [3.0, 30.0 / 3.6];
/// 1/m (R ~ 167..67 m): full damping straight, none on turns.
const LANELESS_LOW_SPEED_CURVATURE_BP: [f64; 2] = [0.006, 0.015];

pub fn laneless_curvature_smooth_tau(speed: f64, target: f64, previous: f64) -> Result<f64, Error> {
    let speed_weight = interp(speed, &LANELESS_LOW_SPEED_SMOOTH_BP, &[1., 0.])?;
    if speed_weight <= 0. {
        return Ok(LANELESS_CURVATURE_SMOOTH_TAU);
    }
    let magnitude = target.abs().max(previous.abs());
    let straight_weight = interp(magnitude, &LANELESS_LOW_SPEED_CURVATURE_BP, &[1., 0.])?;
    Ok(LANELESS_CURVATURE_SMOOTH_TAU
        + LANELESS_LOW_SPEED_SMOOTH_EXTRA_TAU * speed_weight * straight_weight)
}

#[cfg(test)]
mod laneless_tau_tests {
    use super::laneless_curvature_smooth_tau as tau;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn damps_low_speed_straight_wobble_only() {
        assert!(close(tau(30. / 3.6, 0.001, 0.001).unwrap(), 0.10));
        assert!(close(tau(25., 0.001, 0.001).unwrap(), 0.10));
        assert!(close(tau(3., 0.002, 0.001).unwrap(), 0.26));
        let mid = tau(20. / 3.6, 0.002, 0.002).unwrap();
        assert!(0.15 < mid && mid < 0.22);
        assert!(close(tau(3., 0.020, 0.005).unwrap(), 0.10));
        assert!(close(tau(3., 0.002, -0.020).unwrap(), 0.10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The per-frame step a jerk limit allows at 20 m/s (0.01 s frames).
    fn step(jerk: f64) -> f64 {
        jerk / 20.0_f64.powi(2) * 0.01
    }

    #[test]
    fn normal_limits_are_unchanged() {
        // 20 m/s (72 km/h): jerk 5 allows 0.000125 1/m per frame, 4.5 m/s²
        // allows 0.01125 1/m, and the absolute limit is 0.2 1/m.
        let (value, _) = clip_curvature(20., 0., 0.5, 0., false).unwrap();
        assert!((value - step(MAX_LATERAL_JERK)).abs() < 1e-12);
        // Inside every limit nothing moves.
        let (value, limited) = clip_curvature(20., 0.005, 0.005, 0., false).unwrap();
        assert!((value - 0.005).abs() < 1e-12);
        assert!(!limited);
        // A held request above the acceleration limit is clipped to 4.5 m/s².
        let (value, limited) = clip_curvature(20., 0.015, 0.015, 0., false).unwrap();
        assert!((value - 0.01125).abs() < 1e-12);
        assert!(limited);
        // From 120 km/h the acceleration limit is 3.0 m/s² (0.001875 1/m).
        let (value, _) = clip_curvature(40., 0.003, 0.003, 0., false).unwrap();
        assert!((value - 0.001875).abs() < 1e-12);
        // A held request above 0.2 1/m stops at 0.2 (at 1 m/s the acceleration
        // limit is far above the curvature limit, so this one binds).
        let (value, limited) = clip_curvature(1., 0.3, 0.3, 0., false).unwrap();
        assert!((value - 0.2).abs() < 1e-12);
        assert!(limited);
    }

    #[test]
    fn up_limits_move_each_boundary() {
        // Jerk 7 instead of 5: the same request may move further per frame.
        let (up, _) = clip_curvature(20., 0., 0.5, 0., true).unwrap();
        assert!((up - step(K9_UP_MAX_LATERAL_JERK)).abs() < 1e-12);
        assert!(up > step(MAX_LATERAL_JERK));
        // 6.5 m/s² at 72 km/h (0.01625 1/m) instead of 4.5 (0.01125 1/m).
        let (up, limited) = clip_curvature(20., 0.015, 0.015, 0., true).unwrap();
        assert!((up - 0.015).abs() < 1e-12);
        assert!(!limited);
        // From 120 km/h 4.5 m/s² (0.0028125 1/m) instead of 3.0 (0.001875).
        let (up, _) = clip_curvature(40., 0.003, 0.003, 0., true).unwrap();
        assert!((up - 0.0028125).abs() < 1e-12);
        // A held request above 0.2 1/m goes to 0.4 instead.
        let (up, limited) = clip_curvature(1., 0.3, 0.3, 0., true).unwrap();
        assert!((up - 0.3).abs() < 1e-12);
        assert!(!limited);
    }

    #[test]
    fn boundaries_look_up_roll_and_symmetry() {
        // A held request above the acceleration limit is clipped to the limit
        // itself, so each speed shows its exact allowance.
        let accel = |speed: f64, up: bool| {
            let allowed = if up {
                match speed {
                    s if s <= 80. / 3.6 => 6.5,
                    s if s >= 120. / 3.6 => 4.5,
                    s => 6.5 - 2. * (s - 80. / 3.6) / (120. / 3.6 - 80. / 3.6),
                }
            } else {
                match speed {
                    s if s <= 80. / 3.6 => 4.5,
                    s if s >= 120. / 3.6 => 3.,
                    s => 4.5 - 1.5 * (s - 80. / 3.6) / (120. / 3.6 - 80. / 3.6),
                }
            };
            (allowed / speed.powi(2), allowed)
        };
        // 80 km/h, 100 km/h and 120 km/h boundaries: the interpolation runs
        // from the low-speed allowance to the high-speed one, both modes.
        for (speed, up_kmh) in [
            (80. / 3.6, 6.5),
            (100. / 3.6, 5.5),
            (120. / 3.6, 4.5),
            (150. / 3.6, 4.5),
        ] {
            let (bound, allowed) = accel(speed, true);
            assert!((allowed - up_kmh).abs() < 1e-12, "{speed} {allowed}");
            let (value, _) = clip_curvature(speed, 0.02, 0.02, 0., true).unwrap();
            assert!((value - bound).abs() < 1e-12, "{speed} {value} {bound}");
        }
        for (speed, normal_kmh) in [(80. / 3.6, 4.5), (100. / 3.6, 3.75), (120. / 3.6, 3.)] {
            let (bound, allowed) = accel(speed, false);
            assert!((allowed - normal_kmh).abs() < 1e-12, "{speed} {allowed}");
            let (value, _) = clip_curvature(speed, 0.02, 0.02, 0., false).unwrap();
            assert!((value - bound).abs() < 1e-12, "{speed} {value} {bound}");
        }
        // Negative curvature is limited the same way.
        let (value, _) = clip_curvature(20., -0.015, -0.015, 0., false).unwrap();
        assert!((value + 0.01125).abs() < 1e-12);
        let (value, _) = clip_curvature(20., -0.015, -0.015, 0., true).unwrap();
        assert!((value + 0.015).abs() < 1e-12);
        // Roll shifts both acceleration bounds by g*roll.
        let (value, _) = clip_curvature(20., 0.02, 0.02, 0.05, false).unwrap();
        assert!((value - (4.5 + 0.05 * 9.81) / 400.).abs() < 1e-12);
        let (value, _) = clip_curvature(20., -0.02, -0.02, 0.05, false).unwrap();
        assert!((value - (-4.5 + 0.05 * 9.81) / 400.).abs() < 1e-12);
        // Below 1 m/s the calculation still uses 1 m/s (the jerk step shows it).
        let (value, _) = clip_curvature(0.5, 0., 0.5, 0., true).unwrap();
        assert!((value - 7. / 1. * 0.01).abs() < 1e-12);
    }

    #[test]
    fn lag_adjusted_keeps_the_normal_jerk() {
        // The lag filter's own rate uses the EU jerk limit in carrot-wip too,
        // whatever `K9LatLimitUp` says.
        let plan = Plan {
            psis: &[0.05; CONTROL_N],
            curvatures: &[0.; CONTROL_N],
            distances: &[10.; CONTROL_N],
        };
        let value = lag_adjusted(20., 0.2, plan).unwrap();
        assert!((value - step(MAX_LATERAL_JERK) * 5.).abs() < 1e-12);
    }
}
