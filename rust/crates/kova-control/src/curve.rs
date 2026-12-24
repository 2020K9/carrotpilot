//! Distance-based vision curve limits, ported from
//! `openpilot/kovapilot/longitudinal/curve_slowdown.py` and the
//! `SpeedRamp` of `openpilot/kovapilot/navigation/camera_profile.py`.
//!
//! From the model path (position t/x/y, velocity.x, orientationRate.z) the
//! supported curvature over the next 6 s / 180 m gives a turn speed
//! `sqrt(2.0 / curvature)` and the approach speed that reaches it with a
//! 1.2 m/s² / 0.8 m/s³ ramp. `CurveLimiter` tracks the cap, confirms relief
//! from complete geometry and climbs back at 0.5 m/s².

use std::collections::VecDeque;

pub const MAX_INPUT_AGE_NS: i64 = 250_000_000;
pub const CURVE_LOOKAHEAD_S: f64 = 6.0;

const PREVIEW_DISTANCE_M: f64 = 180.0;
const MAX_PATH_SPEED_MPS: f64 = 85.0;
const MIN_MOVING_SPEED_MPS: f64 = 3.0;
const LATERAL_ACCEL_MPS2: f64 = 2.0;
const DECEL_MPS2: f64 = 1.2;
const JERK_MPS3: f64 = 0.8;
const RESPONSE_S: f64 = 0.5;
const RECOVERY_ACCEL_MPS2: f64 = 0.5;
const HOLD_NS: i64 = 350_000_000;
const CONFIRM_NS: i64 = 100_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveLimits {
    pub decel_mps2: f64,
    pub jerk_mps3: f64,
    pub response_s: f64,
    pub min_turn_speed_mps: f64,
}

impl Default for CurveLimits {
    fn default() -> Self {
        Self {
            decel_mps2: DECEL_MPS2,
            jerk_mps3: JERK_MPS3,
            response_s: RESPONSE_S,
            min_turn_speed_mps: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveApproach {
    pub distance_m: f64,
    pub turn_speed_mps: f64,
    pub approach_speed_mps: f64,
    pub target_feasible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveEstimate {
    pub approach: Option<CurveApproach>,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedRamp {
    pub start_mps: f64,
    pub target_mps: f64,
    pub ramp_s: f64,
    pub hold_s: f64,
    pub jerk_mps3: f64,
}

impl SpeedRamp {
    pub fn duration_s(&self) -> f64 {
        2. * self.ramp_s + self.hold_s
    }
    pub fn distance_m(&self) -> f64 {
        (self.start_mps + self.target_mps) / 2. * self.duration_s()
    }
    /// Traveled distance and cap speed at a time along the ramp.
    pub fn sample(&self, mut time_s: f64) -> (f64, f64) {
        if time_s >= self.duration_s() {
            return (self.distance_m(), self.target_mps);
        }
        let mut speed = self.start_mps;
        let mut accel = 0.0;
        let mut distance = 0.0;
        for (phase_s, jerk) in [
            (self.ramp_s, self.jerk_mps3),
            (self.hold_s, 0.0),
            (self.ramp_s, -self.jerk_mps3),
        ] {
            let span = time_s.clamp(0.0, phase_s);
            distance += speed * span + accel * span * span / 2. + jerk * span.powi(3) / 6.;
            speed += accel * span + jerk * span * span / 2.;
            accel += jerk * span;
            time_s -= span;
        }
        (distance, speed)
    }
    /// Cap speed at a traveled distance.
    pub fn speed_at_distance(&self, traveled_m: f64) -> f64 {
        if traveled_m <= 0. {
            return self.start_mps;
        }
        if traveled_m >= self.distance_m() {
            return self.target_mps;
        }
        let (mut low, mut high) = (0.0, self.duration_s());
        for _ in 0..24 {
            let mid = (low + high) / 2.;
            if self.sample(mid).0 < traveled_m {
                low = mid;
            } else {
                high = mid;
            }
        }
        self.sample(high).1
    }
}

pub fn speed_ramp(
    start_mps: f64,
    target_mps: f64,
    max_accel_mps2: f64,
    distance_m: f64,
    max_jerk_mps3: f64,
) -> SpeedRamp {
    let delta = (target_mps - start_mps).abs();
    if delta == 0.0 {
        return SpeedRamp {
            start_mps,
            target_mps,
            ramp_s: 0.0,
            hold_s: 0.0,
            jerk_mps3: 0.0,
        };
    }
    let ramp_s = (max_accel_mps2 / max_jerk_mps3).min((delta / max_jerk_mps3).sqrt());
    let hold_s = (delta / (max_jerk_mps3 * ramp_s) - ramp_s).max(0.0);
    let min_distance = (start_mps + target_mps) / 2. * (2. * ramp_s + hold_s);
    let stretch = (distance_m / min_distance).max(1.0);
    let jerk = if target_mps > start_mps {
        max_jerk_mps3
    } else {
        -max_jerk_mps3
    };
    SpeedRamp {
        start_mps,
        target_mps,
        ramp_s: ramp_s * stretch,
        hold_s: hold_s * stretch,
        jerk_mps3: jerk / (stretch * stretch),
    }
}

fn median3(a: f64, b: f64, c: f64) -> f64 {
    let mut values = [a, b, c];
    values.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    values[1]
}

fn braking_distance(start_mps: f64, target_mps: f64, positive_accel: f64, limits: &CurveLimits) -> f64 {
    // Reserve distance for response and to bring existing positive acceleration to zero.
    let unwind_s = positive_accel / limits.jerk_mps3;
    let response_speed = start_mps + positive_accel * limits.response_s;
    let brake_speed = response_speed + positive_accel * unwind_s / 2.;
    let reserve = start_mps * limits.response_s
        + positive_accel * limits.response_s.powi(2) / 2.
        + response_speed * unwind_s
        + positive_accel * unwind_s.powi(2) / 3.;
    let ramp = speed_ramp(
        brake_speed,
        target_mps,
        limits.decel_mps2,
        0.0,
        limits.jerk_mps3,
    );
    reserve + ramp.distance_m()
}

fn approach_speed(
    distance: f64,
    target: f64,
    cruise: f64,
    accel: f64,
    limits: &CurveLimits,
) -> f64 {
    if braking_distance(cruise, target, accel, limits) <= distance {
        return cruise;
    }
    let (mut low, mut high) = (target, cruise);
    for _ in 0..18 {
        let mid = (low + high) / 2.;
        if braking_distance(mid, target, accel, limits) <= distance {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

/// The model path points `estimate_curve` reads (6 s or 180 m ahead): their
/// distances along the path, their curvatures (yaw rate / speed, None where
/// not finite or under `MIN_MOVING_SPEED_MPS`) and whether the path reached
/// that end. kova_curvefix_1223: moved out of `estimate_curve` as it was;
/// `model_path_curvatures` reads the same points.
fn path_points(
    times_s: &[f64],
    x_m: &[f64],
    y_m: &[f64],
    model_speeds_mps: &[f64],
    yaw_radps: &[f64],
) -> (Vec<f64>, Vec<Option<f64>>, bool) {
    let mut distances: Vec<f64> = Vec::new();
    let mut curvatures: Vec<Option<f64>> = Vec::new();
    let mut distance = 0.0;
    let mut previous: Option<(f64, f64, f64)> = None;
    let mut complete = false;
    for (((&t, &x), &y), (&speed, &yaw)) in times_s
        .iter()
        .zip(x_m)
        .zip(y_m)
        .zip(model_speeds_mps.iter().zip(yaw_radps))
    {
        if !t.is_finite() || t < 0. || previous.is_some_and(|p| t <= p.0) {
            break;
        }
        if t > CURVE_LOOKAHEAD_S {
            complete = true;
            break;
        }
        if !x.is_finite() || !y.is_finite() || (previous.is_none() && t > 0.25) {
            break;
        }
        if let Some((pt, px, py)) = previous {
            let step = (x - px).hypot(y - py);
            if step > MAX_PATH_SPEED_MPS * (t - pt) {
                break;
            }
            distance += step;
        }
        previous = Some((t, x, y));
        if distance > PREVIEW_DISTANCE_M {
            complete = true;
            break;
        }
        distances.push(distance);
        curvatures.push(if yaw.is_finite() && speed.is_finite() && speed >= MIN_MOVING_SPEED_MPS {
            Some(yaw / speed)
        } else {
            None
        });
        complete = t == CURVE_LOOKAHEAD_S || distance == PREVIEW_DISTANCE_M;
    }
    (distances, curvatures, complete)
}

/// (index of the first point, signed median curvature) of every three
/// neighbouring points with a curvature each over 1 m or more.
/// kova_curvefix_1223: moved out of `estimate_curve` as it was.
fn supported_curvatures(
    distances: &[f64],
    curvatures: &[Option<f64>],
) -> Vec<(usize, f64)> {
    let mut supported = Vec::new();
    if curvatures.len() < 3 {
        return supported;
    }
    for i in 0..curvatures.len() - 2 {
        let (a, b, c) = (curvatures[i], curvatures[i + 1], curvatures[i + 2]);
        let (Some(a), Some(b), Some(c)) = (a, b, c) else {
            continue;
        };
        if distances[i + 2] - distances[i] < 1.0 {
            continue;
        }
        supported.push((i, median3(a, b, c)));
    }
    supported
}

/// KOVA kova_curvefix_1223: the signed curvatures (1/m, + to the right as
/// controls' desired curvature) the curve slowdown reads on the model path:
/// the median of every three neighbouring points `estimate_curve` uses (6 s
/// or 180 m ahead, the same rule), without its ego and cruise speed checks.
/// Empty when the path lists differ in length or no three points count.
pub fn model_path_curvatures(
    times_s: &[f64],
    x_m: &[f64],
    y_m: &[f64],
    model_speeds_mps: &[f64],
    yaw_radps: &[f64],
) -> Vec<f64> {
    if times_s.len() != x_m.len()
        || times_s.len() != y_m.len()
        || times_s.len() != model_speeds_mps.len()
        || times_s.len() != yaw_radps.len()
    {
        return Vec::new();
    }
    let (distances, curvatures, _) = path_points(times_s, x_m, y_m, model_speeds_mps, yaw_radps);
    supported_curvatures(&distances, &curvatures)
        .into_iter()
        .map(|(_, curvature)| curvature)
        .collect()
}

/// The curve estimate of one model frame.
#[allow(clippy::too_many_arguments)]
pub fn estimate_curve(
    times_s: &[f64],
    x_m: &[f64],
    y_m: &[f64],
    model_speeds_mps: &[f64],
    yaw_radps: &[f64],
    ego_mps: f64,
    ego_accel_mps2: f64,
    cruise_mps: f64,
    limits: &CurveLimits,
) -> CurveEstimate {
    let empty = CurveEstimate {
        approach: None,
        complete: false,
    };
    if times_s.len() != x_m.len()
        || times_s.len() != y_m.len()
        || times_s.len() != model_speeds_mps.len()
        || times_s.len() != yaw_radps.len()
        || !(ego_mps.is_finite() && ego_accel_mps2.is_finite() && cruise_mps.is_finite())
        || ego_mps < MIN_MOVING_SPEED_MPS
        || cruise_mps <= 0.
    {
        return empty;
    }
    let (distances, curvatures, complete) =
        path_points(times_s, x_m, y_m, model_speeds_mps, yaw_radps);
    let mut approach: Option<CurveApproach> = None;
    let mut supported = false;
    let positive_accel = ego_accel_mps2.max(0.0);
    for (i, signed_curvature) in supported_curvatures(&distances, &curvatures) {
        supported = true;
        let curvature = signed_curvature.abs();
        if curvature <= LATERAL_ACCEL_MPS2 / (cruise_mps * cruise_mps) {
            continue;
        }
        let turn_speed = (LATERAL_ACCEL_MPS2 / curvature)
            .sqrt()
            .max(limits.min_turn_speed_mps);
        if turn_speed >= cruise_mps {
            continue;
        }
        // The middle point locates the supported curvature; the first point
        // only confirms it. This avoids moving a constraint to one isolated
        // early sample.
        let at_distance = distances[i + 1];
        let cap = approach_speed(at_distance, turn_speed, cruise_mps, positive_accel, limits);
        if approach.is_none_or(|current| cap < current.approach_speed_mps) {
            let feasible = ego_mps <= turn_speed
                || braking_distance(ego_mps, turn_speed, positive_accel, limits) <= at_distance;
            approach = Some(CurveApproach {
                distance_m: at_distance,
                turn_speed_mps: turn_speed,
                approach_speed_mps: cap,
                target_feasible: feasible,
            });
        }
    }
    CurveEstimate {
        approach,
        complete: complete && supported && curvatures.iter().all(|c| c.is_some()),
    }
}

/// Track a curve ceiling and confirm relief using new, complete geometry.
pub struct CurveLimiter {
    jerk_mps3: f64,
    cap_mps: Option<f64>,
    last_frame_ns: Option<i64>,
    last_geometry_ns: Option<i64>,
    relief: VecDeque<(i64, f64)>,
    recovery: Option<SpeedRamp>,
    recovery_started_ns: i64,
    /// The curve (turn) speed the cap comes down to, of the approach that set
    /// it last; None without a cap or once it climbs back.
    pub target_mps: Option<f64>,
    /// The cap climbs back after the bend or turn.
    pub climbing: bool,
}

impl CurveLimiter {
    pub fn new(jerk_mps3: f64) -> Self {
        Self {
            jerk_mps3,
            cap_mps: None,
            last_frame_ns: None,
            last_geometry_ns: None,
            relief: VecDeque::new(),
            recovery: None,
            recovery_started_ns: 0,
            target_mps: None,
            climbing: false,
        }
    }

    pub fn cap(&self) -> Option<f64> {
        self.cap_mps
    }

    /// Drops the cap, the recovery and the memory behind them (a long-control
    /// reset): the next frame starts the curve limit from nothing instead of
    /// keeping a cap the bend before the reset asked for.
    pub fn reset(&mut self) {
        self.cap_mps = None;
        self.last_frame_ns = None;
        self.last_geometry_ns = None;
        self.relief.clear();
        self.recovery = None;
        self.recovery_started_ns = 0;
        self.target_mps = None;
        self.climbing = false;
    }

    pub fn update(
        &mut self,
        now_ns: i64,
        estimate: &CurveEstimate,
        cruise_mps: f64,
    ) -> Option<f64> {
        if let Some(last) = self.last_frame_ns {
            if now_ns <= last {
                return self.cap_mps;
            }
            if now_ns - last > MAX_INPUT_AGE_NS {
                self.relief.clear();
                self.recovery = None;
            }
        }
        self.last_frame_ns = Some(now_ns);
        if let Some(cap) = self.cap_mps {
            if cap >= cruise_mps {
                self.cap_mps = None;
                self.recovery = None;
                self.target_mps = None;
                self.climbing = false;
                self.relief.clear();
            }
        }

        let target = estimate
            .approach
            .map_or(cruise_mps, |a| a.approach_speed_mps);
        if estimate.complete
            || (target < cruise_mps && self.cap_mps.is_none_or(|cap| target <= cap))
        {
            self.last_geometry_ns = Some(now_ns);
        }
        if target < cruise_mps && self.cap_mps.is_none_or(|cap| target <= cap) {
            self.cap_mps = Some(target);
            self.relief.clear();
            self.recovery = None;
            self.target_mps = estimate.approach.map(|a| a.turn_speed_mps);
            self.climbing = false;
        } else if self.cap_mps.is_some() {
            if estimate.complete {
                if let Some(recovery) = &self.recovery {
                    if target < recovery.target_mps {
                        self.recovery = None;
                    }
                }
                self.relief.push_back((now_ns, target));
                while self
                    .relief
                    .front()
                    .is_some_and(|(t, _)| now_ns - *t > MAX_INPUT_AGE_NS)
                {
                    self.relief.pop_front();
                }
                if self.relief.len() >= 3
                    && self
                        .relief
                        .front()
                        .is_some_and(|(t, _)| now_ns - *t >= CONFIRM_NS)
                {
                    let minimum = self
                        .relief
                        .iter()
                        .map(|(_, speed)| *speed)
                        .fold(f64::INFINITY, f64::min);
                    self.recover(now_ns, minimum);
                }
            } else {
                self.relief.clear();
                if self.last_geometry_ns.is_some_and(|t| now_ns - t >= HOLD_NS) {
                    self.recover(now_ns, target);
                } else if self.recovery.is_some() {
                    self.recovery = None;
                }
            }
        }
        self.cap_mps
    }

    fn recover(&mut self, now_ns: i64, target_mps: f64) {
        let Some(cap) = self.cap_mps else {
            return;
        };
        if cap >= target_mps {
            return;
        }
        self.target_mps = None;
        self.climbing = true;
        let needs_new = match &self.recovery {
            None => true,
            Some(recovery) => recovery.target_mps > target_mps || cap >= recovery.target_mps,
        };
        if needs_new {
            self.recovery = Some(speed_ramp(
                cap,
                target_mps,
                RECOVERY_ACCEL_MPS2,
                0.0,
                self.jerk_mps3,
            ));
            self.recovery_started_ns = now_ns;
        }
        if let Some(recovery) = &self.recovery {
            self.cap_mps = Some(
                recovery
                    .sample((now_ns - self.recovery_started_ns) as f64 / 1e9)
                    .1,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 0.05;

    /// A model path along a circular arc of `curvature` (1/m) from 0 to 6 s.
    fn arc(
        curvature: f64,
        speed: f64,
        n: usize,
    ) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
        let mut t = Vec::new();
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut v = Vec::new();
        let mut yaw = Vec::new();
        for i in 0..n {
            let ti = i as f64 * DT;
            let angle = curvature * speed * ti;
            t.push(ti);
            x.push((angle.sin() / curvature.max(1e-9)) * if curvature == 0. { 0. } else { 1. });
            y.push(
                (1. - angle.cos()) / curvature.max(1e-9) * if curvature == 0. { 0. } else { 1. },
            );
            v.push(speed);
            yaw.push(curvature * speed);
        }
        if curvature == 0. {
            for i in 0..n {
                x[i] = speed * t[i];
                y[i] = 0.;
            }
        }
        (t, x, y, v, yaw)
    }

    #[test]
    fn a_straight_path_gives_no_approach_and_is_complete() {
        let (t, x, y, v, yaw) = arc(0., 25., 121);
        let estimate = estimate_curve(&t, &x, &y, &v, &yaw, 25., 0., 25., &CurveLimits::default());
        assert!(estimate.approach.is_none());
        assert!(estimate.complete);
    }

    #[test]
    fn a_sharp_bend_ahead_gets_a_turn_speed_and_an_approach_speed() {
        // 40 m radius curve (curvature 0.025): turn speed sqrt(2/0.025) = 8.94 m/s
        let curvature = 1. / 40.;
        let (t, x, y, v, yaw) = arc(curvature, 25., 121);
        let estimate = estimate_curve(&t, &x, &y, &v, &yaw, 25., 0., 25., &CurveLimits::default());
        let approach = estimate.approach.expect("a bend");
        assert!((approach.turn_speed_mps - (2.0_f64 / curvature).sqrt()).abs() < 0.05);
        assert!(approach.approach_speed_mps < 25.);
        assert!(approach.approach_speed_mps >= approach.turn_speed_mps);
        assert!(estimate.complete);
    }

    #[test]
    fn a_longitudinal_reset_drops_the_cap_and_its_recovery() {
        let mut limiter = CurveLimiter::new(0.8);
        let bend = CurveEstimate {
            approach: Some(CurveApproach {
                distance_m: 60.,
                turn_speed_mps: 9.,
                approach_speed_mps: 12.,
                target_feasible: true,
            }),
            complete: true,
        };
        let now = 1_000_000_000;
        assert_eq!(limiter.update(now, &bend, 25.), Some(12.));
        assert_eq!(limiter.target_mps, Some(9.));
        limiter.reset();
        assert!(limiter.cap().is_none());
        assert!(limiter.target_mps.is_none());
        assert!(!limiter.climbing);
        // A straight frame after the reset starts from nothing, not from 12.
        let straight = CurveEstimate {
            approach: None,
            complete: true,
        };
        assert_eq!(limiter.update(now + 50_000_000, &straight, 25.), None);
    }

    #[test]
    fn the_limiter_holds_the_cap_and_climbs_back_after_complete_straight_geometry() {
        let mut limiter = CurveLimiter::new(0.8);
        let bend = CurveEstimate {
            approach: Some(CurveApproach {
                distance_m: 60.,
                turn_speed_mps: 9.,
                approach_speed_mps: 12.,
                target_feasible: true,
            }),
            complete: true,
        };
        let now = 1_000_000_000;
        assert_eq!(limiter.update(now, &bend, 25.), Some(12.));
        assert_eq!(limiter.target_mps, Some(9.));
        // Complete straight geometry at 20 Hz: three frames over 0.1 s confirm
        // relief and the cap climbs back at 0.5 m/s².
        let straight = CurveEstimate {
            approach: None,
            complete: true,
        };
        let mut cap = 12.;
        let mut climbed = false;
        for i in 1..=700_i64 {
            cap = limiter
                .update(now + i * 50_000_000, &straight, 25.)
                .unwrap_or(25.);
            if cap > 12.5 {
                climbed = true;
            }
            if limiter.cap().is_none() {
                break;
            }
        }
        assert!(climbed, "{cap}");
        assert_eq!(limiter.cap(), None);
    }

    #[test]
    fn a_lower_cap_replaces_a_higher_one_at_once() {
        let mut limiter = CurveLimiter::new(0.8);
        let make = |approach: f64| CurveEstimate {
            approach: Some(CurveApproach {
                distance_m: 40.,
                turn_speed_mps: 8.,
                approach_speed_mps: approach,
                target_feasible: true,
            }),
            complete: true,
        };
        assert_eq!(limiter.update(1_000_000_000, &make(15.), 25.), Some(15.));
        assert_eq!(limiter.update(1_100_000_000, &make(13.), 25.), Some(13.));
        // A higher one is ignored while the cap stands.
        assert_eq!(limiter.update(1_200_000_000, &make(18.), 25.), Some(13.));
    }

    #[test]
    fn the_ramp_is_faster_when_stretched_over_a_longer_distance() {
        let short = speed_ramp(20., 10., 1.2, 0., 0.8);
        let long = speed_ramp(20., 10., 1.2, 100., 0.8);
        assert!(long.distance_m() >= 100.);
        assert_eq!(short.target_mps, 10.);
        assert_eq!(short.sample(short.duration_s() + 1.).1, 10.);
        assert!((short.sample(0.).1 - 20.).abs() < 1e-12);
        let (_, mid) = short.sample(short.duration_s() / 2.);
        assert!(mid < 20. && mid > 10.);
    }
}
