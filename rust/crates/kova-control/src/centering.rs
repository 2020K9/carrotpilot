//! KovaPilot lane centering, ported from
//! `openpilot/kovapilot/lateral/lane_centering.py` (steering.lane_centering
//! and steering.lane_centering_low, kova_lanemode2_1202 / kova_lclowflag_1205).
//!
//! Above 30 km/h (`Centering`) a small, bounded curvature is added to the
//! model's own curvature so the car follows the centre of its ego lane:
//!   * P: pure pursuit, `2 (centre - path) / L²` at the lookahead L (2 s of
//!     travel, 15..50 m);
//!   * I: the car's offset from the lane centre 5 m ahead, integrated
//!     (0.02 m/s² per m per s, at most 0.08 m/s², leaking over 2 s).
//! Both in lateral acceleration (curvature × v²); the sum is capped at
//! 0.15 m/s² on a straight road plus 0.15 per m/s² of the road's lateral
//! acceleration (up to 3 m/s²), smoothed over 0.5 s, rate-limited to
//! 0.4 m/s²/s and ramped in over 1 s / out over 0.5 s.
//!
//! KOVA keeps the car inside: when the car is already past the lane centre to
//! the left (the centre line side) or, in a curve (road lateral acceleration
//! over 0.5 m/s²), to its outside, the correction toward that side is cut down
//! to 0 over 0.5 s (`CUT_RAMP_S`, kova_rampfix_0101) from the force of the
//! frame before, and the integral does not grow toward it. `both lines sure`
//! has a hysteresis (on at 0.6, off below 0.5) and a curve whose outer line
//! alone is faint counts as sure (kova_rampfix_1229).
//!
//! Below 30 km/h (`LowLearner`) it learns where the car stays in the lane per
//! speed band (7.5, 15, 25 km/h; at most 0.30 m) on a straight road and moves
//! the target that much towards the lane centre, handing over to the setting
//! above between 25 and 30 km/h.
//!
//! Conditions: steering active, no driver steering (and 1 s after), no turn
//! signal or lane change (and 2 s after), no model turn/lane-change desire
//! (sum of desire 1-4 ≥ 0.2). What was learned belongs to one car and one
//! model key and is kept as JSON (Params `KovaLaneCenteringLearned`).
//!
//! Two 당근웹 도구 switches turn the two halves off independently:
//! `KovaLaneCentering` (the above 30 km/h centring) and
//! `KovaLowSpeedCentering` (the below 30 km/h learner), both on by default.

use serde_json::{json, Value};

/// Seconds between control steps when not told otherwise (controlsd 100 Hz).
pub const DT_DEFAULT: f64 = 0.01;
const MIN_SPEED: f64 = 30. / 3.6;
const LOOKAHEAD_S: f64 = 2.;
const LOOKAHEAD_MIN: f64 = 15.;
const LOOKAHEAD_MAX: f64 = 50.;
const CAR_POINT: f64 = 5.;
const INTEGRAL_GAIN: f64 = 0.02;
const INTEGRAL_MAX: f64 = 0.08;
const INTEGRAL_LEAK_S: f64 = 2.;
const ACCEL_MAX: f64 = 0.15;
const STRENGTH_MAX: f64 = 2.;
const RAMP_IN_S: f64 = 1.;
const RAMP_OUT_S: f64 = 0.5;
const LINE_PROB_MIN: f64 = 0.5;
const WIDTH_MIN: f64 = 2.6;
const WIDTH_MAX: f64 = 4.3;
const CAR_OFFSET_MAX: f64 = 0.8;
const PATH_OFFSET_MAX: f64 = 0.6;
const PATH_OFFSET_MAX_CURVE: f64 = 0.9;
const CURVE_CAP_GAIN: f64 = 0.15;
const CURVE_ACCEL_MAX: f64 = 3.;
const CURVE_FULL: f64 = 1.5;
const CURVATURE_MAX: f64 = 1. / 80.;
const CONFIDENT_PROB: f64 = 0.6;
/// KOVA kova_rampfix_0101: once both lines were at `CONFIDENT_PROB` they stay
/// sure until one falls below this (`lines_sure`, `Centering.lines_sure`).
const CONFIDENT_OFF_PROB: f64 = 0.5;
const PATH_OFFSET_MAX_CONFIDENT: f64 = 2.0;
const CAR_OFFSET_MAX_CONFIDENT: f64 = 1.5;
const CURVATURE_MAX_CONFIDENT: f64 = 1. / 50.;
const LANE_JUMP: f64 = 0.7;
const LANE_JUMP_HOLD_S: f64 = 1.;
const ACCEL_TAU_S: f64 = 0.5;
const ACCEL_RATE_MAX: f64 = 0.4;
/// KOVA kova_rampfix_0101: the cut toward an outer side goes down to 0 over
/// this from the force of the frame before the cut began, same step a frame.
const CUT_RAMP_S: f64 = 0.5;
/// `TURN_BACK_STEP_MIN`: the step where the path's x first stops increasing
/// must be at least this long to count as the path turning back (a stop or a
/// wobble ahead moves less). KOVA kova_rampinA_1224.
const TURN_BACK_STEP_MIN: f64 = 0.5;

// KOVA: a side of the lane is the outside of a curve above this road lateral acceleration.
const OUTSIDE_CURVE_ACCEL: f64 = 0.5;
// KOVA kova_rampfix_1229: in a curve (over OUTSIDE_CURVE_ACCEL) the lines count
// as sure also when only the outer line is faint: the inner line at least
// FAINT_OUTER_INNER_PROB, the outer one at least FAINT_OUTER_OUTER_PROB and
// the lane 5 m ahead (centre at CAR_POINT) this wide (outer_line_faint()).
const FAINT_OUTER_INNER_PROB: f64 = 0.6;
const FAINT_OUTER_OUTER_PROB: f64 = 0.2;
const FAINT_OUTER_WIDTH_MIN: f64 = 2.8;
const FAINT_OUTER_WIDTH_MAX: f64 = 3.8;
const LEFT: f64 = -1.;

// KOVA holds after the condition ends.
const DRIVER_STEER_HOLD_S: f64 = 1.0;
const LANE_CHANGE_HOLD_S: f64 = 2.0;
const DESIRE_MIN: f64 = 0.2;

// KOVA steering.lane_centering_low (kova_lclowflag_1205, the lc_L2 prototype).
pub const LEARNED_PARAM: &str = "KovaLaneCenteringLearned";
const LEARNED_VERSION: i64 = 1;
const LOW_BANDS_KPH: [f64; 3] = [7.5, 15., 25.];
const LOW_SHIFT_MAX: f64 = 0.30;
const LOW_SHIFT_RATE: f64 = 0.01;
const LOW_RAMP_S: f64 = 3.;
const LOW_ON_KPH: f64 = 5.;
const LOW_OFF_KPH: f64 = 3.;
const LOW_LEARN_KPH_MIN: f64 = 5.;
const LOW_LEARN_KPH_MAX: f64 = 30.;
const LOW_LEARN_DELAY_S: f64 = 3.;
const LOW_ROAD_CURVATURE_MAX: f64 = 1. / 300.;
const LOW_ROAD_FIT_X: f64 = 30.;
const LOW_LOST_S: f64 = 10.;
const LOW_LOST_RAMP_S: f64 = 5.;
const LOW_HANDOVER_KPH: (f64, f64) = (25., 30.);
const LOW_CURVATURE_SANE: f64 = 0.2;
const LOW_CLAMP_TAU_S: f64 = 17.;
const LOW_LEARN_T_GROW: bool = true;
const LOW_LEARN_T_S: f64 = 300.;
const LOW_T_GROW_BASE_S: f64 = 60.;
const LOW_T_GROW_GAIN: f64 = 0.9;
const LOW_T_GROW_MAX_S: f64 = 600.;
const LOW_SAVE_S: f64 = 60.;

/// `modelV2.meta.kovaLaneCentering` state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Off,
    Idle,
    Active,
    Fading,
}

impl State {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Idle => "idle",
            Self::Active => "active",
            Self::Fading => "fading",
        }
    }
}

/// What one control step needs (the `Inputs` of `LaneCentering.update_modeld`).
pub struct Inputs<'a> {
    pub lat_active: bool,
    pub speed: f64,
    pub steering_pressed: bool,
    /// The driver's turn signal.
    pub driver_blinker: bool,
    /// A lane change (DesireHelper) is waiting/starting/finishing.
    pub lane_change: bool,
    /// AutoLaneChange in progress.
    pub auto_lane_change: bool,
    /// AutoLaneChange returning / settling into the new lane.
    pub returning: bool,
    /// modelV2 navigation turn signal.
    pub nav_turn_signal: bool,
    /// modelV2.meta.desireState[1..5] summed.
    pub desire: f64,
    pub model_curvature: f64,
    pub lane_x: &'a [f64],
    pub left_y: &'a [f64],
    pub right_y: &'a [f64],
    pub left_prob: f64,
    pub right_prob: f64,
    pub path_x: &'a [f64],
    pub path_y: &'a [f64],
    /// `model_shape_ok`: 33-point lane lines and path are present.
    pub shape_ok: bool,
}

/// Internal sample (the `Sample` dataclass).
#[derive(Clone, Copy)]
pub struct Sample<'a> {
    strength: f64,
    allowed: bool,
    speed: f64,
    model_curvature: f64,
    lane_x: &'a [f64],
    left_y: &'a [f64],
    right_y: &'a [f64],
    left_prob: f64,
    right_prob: f64,
    path_x: &'a [f64],
    path_y: &'a [f64],
    /// KOVA kova_rampfix_0101: `Centering`'s hysteresis holds the lines sure
    /// this frame though one is under `CONFIDENT_PROB` (both at
    /// `CONFIDENT_OFF_PROB` or more); `offsets()` counts them sure.
    sure_held: bool,
}

fn finite_slice(values: &[f64]) -> bool {
    values.iter().all(|value| value.is_finite())
}

/// Linear interpolation of y at x along strictly increasing xs; None outside
/// the data (carrot `at()`).
pub fn at(xs: &[f64], ys: &[f64], x: f64) -> Option<f64> {
    if xs.len() < 2 || xs.len() != ys.len() || !x.is_finite() {
        return None;
    }
    if x < xs[0] || x > xs[xs.len() - 1] {
        return None;
    }
    if !xs.windows(2).all(|w| w[1] > w[0]) {
        // KOVA: a grid that does not increase gives no point.
        return None;
    }
    let index = xs.windows(2).position(|w| x <= w[1])?;
    let (x0, x1) = (xs[index], xs[index + 1]);
    let t = (x - x0) / (x1 - x0);
    let value = ys[index] + t * (ys[index + 1] - ys[index]);
    value.is_finite().then_some(value)
}

pub fn lookahead(speed: f64) -> f64 {
    (speed * LOOKAHEAD_S).clamp(LOOKAHEAD_MIN, LOOKAHEAD_MAX)
}

fn curve_accel(sample: &Sample<'_>) -> f64 {
    (sample.model_curvature * sample.speed * sample.speed)
        .abs()
        .min(CURVE_ACCEL_MAX)
}

/// The lane centre and width at `x`.
fn centre(sample: &Sample<'_>, x: f64) -> Option<(f64, f64)> {
    let left = at(sample.lane_x, sample.left_y, x)?;
    let right = at(sample.lane_x, sample.right_y, x)?;
    Some(((left + right) / 2., right - left))
}

fn path_at(sample: &Sample<'_>, x: f64) -> Option<f64> {
    at(sample.path_x, sample.path_y, x)
}

/// KOVA kova_rampinA_1224: the index of the last model path point before the
/// path turns back (bent past 90 degrees), or None when it does not. The path
/// turns back when, at the first step where x does not increase, that step is
/// at least `TURN_BACK_STEP_MIN` long and goes more sideways than back, and
/// the step before it already went more sideways than forward, to the same
/// side. A path whose x increases all along, stops or wobbles, or jumps back
/// gives None.
pub fn turn_back_end(path_x: &[f64], path_y: &[f64]) -> Option<usize> {
    if path_x.len() < 3 || path_x.len() != path_y.len() {
        return None;
    }
    let dx: Vec<f64> = path_x.windows(2).map(|w| w[1] - w[0]).collect();
    let k = dx.iter().position(|&d| !(d > 0.))?;
    if k < 1
        || !path_x[..k + 2].iter().all(|v| v.is_finite())
        || !path_y[..k + 2].iter().all(|v| v.is_finite())
    {
        return None;
    }
    let back = dx[k];
    let side = path_y[k + 1] - path_y[k];
    let before = dx[k - 1];
    let before_side = path_y[k] - path_y[k - 1];
    (back.hypot(side) >= TURN_BACK_STEP_MIN
        && side.abs() >= -back
        && before_side.abs() >= before
        && side * before_side > 0.)
        .then_some(k)
}

/// `offsets()`'s lookahead point: `path_at()`, and when the path turns back
/// the part of it before the turn (x beyond that part gives None). A path
/// whose x increases all along gives `path_at()` as it is.
fn path_ahead(sample: &Sample<'_>, x: f64) -> Option<f64> {
    if let Some(point) = path_at(sample, x) {
        return Some(point);
    }
    let end = turn_back_end(sample.path_x, sample.path_y)?;
    at(&sample.path_x[..=end], &sample.path_y[..=end], x)
}

/// The centre 5 m ahead less the bend the car's own curvature puts there.
fn car_offset(sample: &Sample<'_>) -> Option<f64> {
    let (centre, _) = centre(sample, CAR_POINT)?;
    Some(centre - sample.model_curvature * CAR_POINT * CAR_POINT / 2.)
}

/// `lines_sure`: `both lines sure` with a hysteresis — on with both lane lines
/// at `CONFIDENT_PROB` or more, once on (`was_sure`) off only when one falls
/// below `CONFIDENT_OFF_PROB`. NaN gives false.
fn lines_sure(sample: &Sample<'_>, was_sure: bool) -> bool {
    let low = if was_sure {
        CONFIDENT_OFF_PROB
    } else {
        CONFIDENT_PROB
    };
    sample.left_prob >= low && sample.right_prob >= low
}

/// KOVA kova_rampfix_1229: a curve whose outer line alone is faint, counted as
/// sure by `offsets()`: road lateral acceleration over `OUTSIDE_CURVE_ACCEL`,
/// the inner line (right when the model curves right, else left) at
/// `FAINT_OUTER_INNER_PROB` or more, the outer one at
/// `FAINT_OUTER_OUTER_PROB` or more and the lane 5 m ahead between
/// `FAINT_OUTER_WIDTH_MIN` and `FAINT_OUTER_WIDTH_MAX` wide.
fn outer_line_faint(sample: &Sample<'_>) -> bool {
    if !((sample.model_curvature * sample.speed * sample.speed).abs() > OUTSIDE_CURVE_ACCEL) {
        return false;
    }
    let (inner, outer) = if sample.model_curvature > 0. {
        (sample.right_prob, sample.left_prob)
    } else {
        (sample.left_prob, sample.right_prob)
    };
    if !(inner >= FAINT_OUTER_INNER_PROB && outer >= FAINT_OUTER_OUTER_PROB) {
        return false;
    }
    centre(sample, CAR_POINT)
        .is_some_and(|(_, width)| (FAINT_OUTER_WIDTH_MIN..=FAINT_OUTER_WIDTH_MAX).contains(&width))
}

/// The car's offset from the lane centre and the path's offset from it at the
/// lookahead (both + when the centre is to the right), or None when the
/// geometry or the conditions do not allow centring.
fn offsets(sample: &Sample<'_>) -> Option<(f64, f64)> {
    // KOVA kova_rampfix_0101: the hysteresis may hold both lines sure.
    let mut sure = (sample.left_prob >= CONFIDENT_PROB && sample.right_prob >= CONFIDENT_PROB)
        || sample.sure_held;
    // KOVA kova_rampfix_1229: a curve whose outer line alone is faint counts as
    // sure, the 0.5 line test included; every other frame as before.
    let faint_outer = !sure && outer_line_faint(sample);
    sure = sure || faint_outer;
    let curvature_max = if sure {
        CURVATURE_MAX_CONFIDENT
    } else {
        CURVATURE_MAX
    };
    if !sample.allowed
        || sample.speed < MIN_SPEED
        || sample.model_curvature.abs() > curvature_max
        || (!faint_outer && (sample.left_prob < LINE_PROB_MIN || sample.right_prob < LINE_PROB_MIN))
    {
        return None;
    }
    let (_, width) = centre(sample, CAR_POINT)?;
    let car = car_offset(sample)?;
    let look = lookahead(sample.speed);
    let (far, _) = centre(sample, look)?;
    // KOVA kova_rampinA_1224: on a path that turns back in a tight ramp,
    // the lookahead point is found on the part before the turn.
    let point = path_ahead(sample, look)?;
    let path = far - point;
    let curve = (curve_accel(sample) / CURVE_FULL).min(1.);
    let (path_max, car_max) = if sure {
        (
            PATH_OFFSET_MAX + (PATH_OFFSET_MAX_CONFIDENT - PATH_OFFSET_MAX) * curve,
            CAR_OFFSET_MAX + (CAR_OFFSET_MAX_CONFIDENT - CAR_OFFSET_MAX) * curve,
        )
    } else {
        (
            PATH_OFFSET_MAX + (PATH_OFFSET_MAX_CURVE - PATH_OFFSET_MAX) * curve,
            CAR_OFFSET_MAX,
        )
    };
    ((WIDTH_MIN..=WIDTH_MAX).contains(&width) && car.abs() <= car_max && path.abs() <= path_max)
        .then_some((car, path))
}

/// KOVA: the sides (LEFT -1, RIGHT +1) the car already is past the lane
/// centre on, toward which nothing may pull.
fn outer_sides(sample: &Sample<'_>, car: Option<f64>) -> Vec<f64> {
    let Some(car) = car else {
        return Vec::new();
    };
    if !car.is_finite() {
        return Vec::new();
    }
    let position = -car; // the car from the lane centre, + right
    let mut sides = Vec::new();
    if position < 0. {
        sides.push(LEFT);
    }
    if (sample.model_curvature * sample.speed * sample.speed).abs() > OUTSIDE_CURVE_ACCEL {
        let outside = -sample.model_curvature.signum();
        if position * outside > 0. && !sides.iter().any(|side| *side == outside) {
            sides.push(outside);
        }
    }
    sides
}

/// `Centering`: blend, integral, the lane centre last frame (lane swap), the
/// hold after a swap and the lateral acceleration added (m/s², + right).
/// KOVA adds `cut`, `integral_held`, the `both lines sure` hysteresis
/// `lines_sure`, and the cut ramp (`cut_level`, `cut_step`, `cut_side`).
pub struct Centering {
    dt: f64,
    blend: f64,
    integral: f64,
    last_car: Option<f64>,
    hold: f64,
    pub accel: f64,
    pub acting: bool,
    pub cut: bool,
    pub integral_held: bool,
    lines_sure: bool,
    cut_level: Option<f64>,
    cut_step: f64,
    cut_side: f64,
}

impl Centering {
    pub fn new(dt: f64) -> Self {
        Self {
            dt,
            blend: 0.,
            integral: 0.,
            last_car: None,
            hold: 0.,
            accel: 0.,
            acting: false,
            cut: false,
            integral_held: false,
            lines_sure: false,
            cut_level: None,
            cut_step: 0.,
            cut_side: 0.,
        }
    }

    /// The curvature to add to the model's this frame.
    pub fn update(&mut self, sample: &Sample<'_>) -> f64 {
        let dt = self.dt;
        let car = car_offset(sample);
        if let (Some(now), Some(before)) = (car, self.last_car) {
            if (now - before).abs() > LANE_JUMP {
                self.hold = LANE_JUMP_HOLD_S;
            }
        }
        self.last_car = car;
        let sides = outer_sides(sample, car);
        self.cut = false;
        self.integral_held = false;
        let held = self.hold > 0.;
        self.hold = (self.hold - dt).max(0.);
        // KOVA kova_rampfix_0101: the force of the frame before (a cut ramps
        // down from it). `both lines sure` with its hysteresis every frame;
        // only a frame it alone holds sure gives offsets() the lines sure.
        let out_before = self.blend * self.accel;
        self.lines_sure = lines_sure(sample, self.lines_sure);
        let held_sample = Sample {
            sure_held: true,
            ..*sample
        };
        let sample = if self.lines_sure
            && !(sample.left_prob >= CONFIDENT_PROB && sample.right_prob >= CONFIDENT_PROB)
        {
            &held_sample
        } else {
            sample
        };
        let found = if sample.strength > 0. && !held {
            offsets(sample)
        } else {
            None
        };
        self.acting = found.is_some();
        if let Some((car, path)) = found {
            self.blend = (self.blend + dt / RAMP_IN_S).min(1.);
            let scale = sample.strength.min(STRENGTH_MAX);
            let limit = INTEGRAL_MAX * scale;
            let mut integral =
                (self.integral + INTEGRAL_GAIN * scale * car * dt).clamp(-limit, limit);
            if sides
                .iter()
                .any(|side| (integral - self.integral) * side > 0.)
            {
                // KOVA: no wind-up toward an outer side.
                integral = self.integral;
                self.integral_held = true;
            }
            self.integral = integral;
            let look = lookahead(sample.speed);
            let pursuit = 2. * path * sample.speed * sample.speed / (look * look);
            let cap = (ACCEL_MAX + CURVE_CAP_GAIN * curve_accel(sample)) * scale;
            let target = (scale * pursuit + self.integral).clamp(-cap, cap);
            let filtered = self.accel + (target - self.accel) * dt / ACCEL_TAU_S;
            let step = ACCEL_RATE_MAX * scale * dt;
            self.accel += (filtered - self.accel).clamp(-step, step);
        } else {
            self.blend = (self.blend - dt / RAMP_OUT_S).max(0.);
            if self.blend < 1e-9 {
                self.blend = 0.;
            }
            self.integral *= (-dt / INTEGRAL_LEAK_S).exp();
            if sample.strength <= 0. {
                self.integral = 0.;
            }
        }
        // KOVA: nothing further out. kova_rampfix_0101: not to 0 in one frame
        // but down to 0 over CUT_RAMP_S from the force of the frame before the
        // cut began, the same step every frame and never more than this
        // frame's update gives; the pull back toward the centre as it is.
        let side = if self.blend > 0. {
            sides.iter().copied().find(|s| self.accel * s > 0.)
        } else {
            None
        };
        if let Some(side) = side {
            if self.cut_level.is_none() || side != self.cut_side {
                self.cut_side = side;
                self.cut_level = Some((out_before * side).max(0.));
                self.cut_step = self.cut_level.unwrap_or(0.) * dt / CUT_RAMP_S;
            }
            let current = self.cut_level.unwrap_or(0.);
            let level = (current - self.cut_step).min(self.blend * self.accel * side);
            self.cut_level = Some(if level > 1e-9 { level } else { 0. });
            let level = self.cut_level.unwrap_or(0.);
            self.accel = if level > 0. {
                side * level / self.blend
            } else {
                0.
            };
            self.cut = true;
        } else {
            self.cut_level = None;
        }
        if self.blend == 0. {
            self.accel = 0.;
            return 0.;
        }
        self.blend * self.accel / sample.speed.max(MIN_SPEED).powi(2)
    }
}

// ---- KOVA steering.lane_centering_low: the learner (lc_L2, mode 'LA') -------

pub fn band_weights(bands: &[f64], kph: f64) -> Vec<f64> {
    let n = bands.len();
    let mut w = vec![0.; n];
    if n == 1 || kph <= bands[0] {
        w[0] = 1.;
        return w;
    }
    if kph >= bands[n - 1] {
        w[n - 1] = 1.;
        return w;
    }
    for k in 0..n - 1 {
        if bands[k] <= kph && kph < bands[k + 1] {
            let f = (kph - bands[k]) / (bands[k + 1] - bands[k]);
            w[k] = 1. - f;
            w[k + 1] = f;
            return w;
        }
    }
    w[n - 1] = 1.;
    w
}

/// Least-squares quadratic coefficient `a` of `y ≈ a x² + b x + c`.
fn quadratic_leading(xs: &[f64], ys: &[f64]) -> Option<f64> {
    let n = xs.len() as f64;
    let (mut s1, mut s2, mut s3, mut s4) = (0., 0., 0., 0.);
    let (mut t0, mut t1, mut t2) = (0., 0., 0.);
    for (x, y) in xs.iter().zip(ys) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let x2 = x * x;
        s1 += x;
        s2 += x2;
        s3 += x2 * x;
        s4 += x2 * x2;
        t0 += y;
        t1 += x * y;
        t2 += x2 * y;
    }
    // Solve [n s1 s2; s1 s2 s3; s2 s3 s4] [c b a]^T = [t0 t1 t2]^T.
    let mut m = [[n, s1, s2, t0], [s1, s2, s3, t1], [s2, s3, s4, t2]];
    for col in 0..3 {
        let mut pivot = col;
        for row in col + 1..3 {
            if m[row][col].abs() > m[pivot][col].abs() {
                pivot = row;
            }
        }
        if m[pivot][col].abs() < 1e-18 {
            return None;
        }
        m.swap(col, pivot);
        let divisor = m[col][col];
        for cell in &mut m[col][col..4] {
            *cell /= divisor;
        }
        for row in 0..3 {
            if row == col {
                continue;
            }
            let factor = m[row][col];
            if factor == 0. {
                continue;
            }
            for k in col..4 {
                m[row][k] -= factor * m[col][k];
            }
        }
    }
    let a = m[2][3];
    a.is_finite().then_some(a)
}

/// The lane centre's curvature from a quadratic fit over 0..30 m (1/m,
/// + right), None without both lines.
pub fn road_curvature(sample: &Sample<'_>) -> Option<f64> {
    let xs = sample.lane_x;
    if xs.len() < 3 || sample.left_y.len() != xs.len() || sample.right_y.len() != xs.len() {
        return None;
    }
    let mut fit_x = Vec::with_capacity(xs.len());
    let mut fit_c = Vec::with_capacity(xs.len());
    for i in 0..xs.len() {
        let x = xs[i];
        if (0. ..=LOW_ROAD_FIT_X).contains(&x) {
            let c = (sample.left_y[i] + sample.right_y[i]) / 2.;
            if !c.is_finite() {
                return None;
            }
            fit_x.push(x);
            fit_c.push(c);
        }
    }
    if fit_x.len() < 3 {
        return None;
    }
    let a = quadratic_leading(&fit_x, &fit_c)?;
    Some(2. * a)
}

fn geometry_low(sample: &Sample<'_>, shift: f64) -> Option<(f64, f64, f64, bool, f64)> {
    let sure = sample.left_prob >= CONFIDENT_PROB && sample.right_prob >= CONFIDENT_PROB;
    let curvature_max = if sure {
        CURVATURE_MAX_CONFIDENT
    } else {
        CURVATURE_MAX
    };
    let (_, width) = centre(sample, CAR_POINT)?;
    let car = car_offset(sample)?;
    let look = lookahead(sample.speed);
    let (far, _) = centre(sample, look)?;
    let point = path_at(sample, look)?;
    let path_shifted = far - (point - shift);
    let curve = (curve_accel(sample) / CURVE_FULL).min(1.);
    let (path_max, car_max) = if sure {
        (
            PATH_OFFSET_MAX + (PATH_OFFSET_MAX_CONFIDENT - PATH_OFFSET_MAX) * curve,
            CAR_OFFSET_MAX + (CAR_OFFSET_MAX_CONFIDENT - CAR_OFFSET_MAX) * curve,
        )
    } else {
        (
            PATH_OFFSET_MAX + (PATH_OFFSET_MAX_CURVE - PATH_OFFSET_MAX) * curve,
            CAR_OFFSET_MAX,
        )
    };
    let ok = sample.model_curvature.abs() <= curvature_max
        && (WIDTH_MIN..=WIDTH_MAX).contains(&width)
        && car.abs() <= car_max
        && path_shifted.abs() <= path_max;
    Some((car, path_shifted, width, ok, point - far))
}

/// `steering.lane_centering_low` below 30 km/h. `s`: the learned shift per
/// band (m, + when the car stays right of the lane centre: the target moves
/// left by s); `n`: the seconds learned per band.
pub struct LowLearner {
    dt: f64,
    bands: [f64; 3],
    s: [f64; 3],
    n: [f64; 3],
    t_learn: f64,
    t_grow: bool,
    s_use: Option<f64>,
    g: f64,
    on: bool,
    on_t: f64,
    lost_t: f64,
    last_car: Option<f64>,
    jump_hold: f64,
    pub dk: f64,
    pub learning: bool,
    clamped: i32,
    held: &'static str,
    pub bad: u32,
    e0: Option<f64>,
    pub at_cap: bool,
    p_f: Option<f64>,
    p_last: Option<f64>,
}

impl LowLearner {
    pub fn new(dt: f64) -> Self {
        Self::with_values(dt, [0.; 3], [0.; 3])
    }

    pub fn with_values(dt: f64, s: [f64; 3], n: [f64; 3]) -> Self {
        Self {
            dt,
            bands: LOW_BANDS_KPH,
            s,
            n,
            t_learn: LOW_LEARN_T_S,
            t_grow: LOW_LEARN_T_GROW,
            s_use: None,
            g: 0.,
            on: false,
            on_t: 0.,
            lost_t: 0.,
            last_car: None,
            jump_hold: 0.,
            dk: 0.,
            learning: false,
            clamped: 0,
            held: "",
            bad: 0,
            e0: None,
            at_cap: false,
            p_f: None,
            p_last: None,
        }
    }

    pub fn s(&self) -> [f64; 3] {
        self.s
    }
    pub fn n(&self) -> [f64; 3] {
        self.n
    }
    pub fn gain(&self) -> f64 {
        self.g
    }
    pub fn shift_used(&self) -> Option<f64> {
        self.s_use
    }

    pub fn disengage(&mut self) {
        self.g = 0.;
        self.on = false;
        self.on_t = 0.;
        self.lost_t = 0.;
        self.s_use = None;
        self.dk = 0.;
        self.learning = false;
        self.last_car = None;
        self.jump_hold = 0.;
        self.p_f = None;
    }

    pub fn shift_target(&self, kph: f64) -> f64 {
        let w = band_weights(&self.bands, kph.max(LOW_LEARN_KPH_MIN));
        let sum: f64 = w.iter().zip(self.s).map(|(wk, sk)| wk * sk).sum();
        sum.clamp(-LOW_SHIFT_MAX, LOW_SHIFT_MAX)
    }

    pub fn handover(&self, kph: f64) -> f64 {
        let (lo, hi) = LOW_HANDOVER_KPH;
        ((hi - kph) / (hi - lo)).clamp(0., 1.)
    }

    /// The curvature to add this frame (0.0 from 30 km/h).
    pub fn update(&mut self, sample: &Sample<'_>, blocked: bool, shape_ok: bool) -> f64 {
        let dt = self.dt;
        let v = sample.speed;
        let kph = v * 3.6;
        self.learning = false;
        self.clamped = 0;
        self.held = "";
        let lane_ok = sample.left_prob >= LINE_PROB_MIN && sample.right_prob >= LINE_PROB_MIN;
        let finite = shape_ok
            && sample.model_curvature.is_finite()
            && sample.model_curvature.abs() <= LOW_CURVATURE_SANE
            && v.is_finite()
            && finite_slice(sample.lane_x)
            && finite_slice(sample.left_y)
            && finite_slice(sample.right_y)
            && finite_slice(sample.path_x)
            && finite_slice(sample.path_y);
        let car5 = if finite { car_offset(sample) } else { None };
        if let (Some(now), Some(before)) = (car5, self.last_car) {
            if (now - before).abs() > LANE_JUMP {
                self.jump_hold = LANE_JUMP_HOLD_S;
            }
        }
        self.last_car = car5;
        let jumped = self.jump_hold > 0.;
        self.jump_hold = (self.jump_hold - dt).max(0.);
        if self.s_use.is_none() {
            self.s_use = Some(self.shift_target(kph));
        }
        let mut s_t = self.shift_target(kph);
        let geo = if finite {
            geometry_low(sample, self.s_use.unwrap_or(0.))
        } else {
            None
        };
        let c0 = if finite { centre(sample, 0.) } else { None };
        self.e0 = c0.map(|(centre, _)| -centre);
        let measured = finite
            && lane_ok
            && geo.is_some()
            && {
                let width = geo.as_ref().map(|g| g.2).unwrap_or(f64::NAN);
                (WIDTH_MIN..=WIDTH_MAX).contains(&width)
            }
            && !jumped;
        if !finite {
            self.bad += 1;
        }
        // on / off / hold
        let mut target_g: Option<f64> = None; // None: hold g as it is
        if !finite || blocked {
            target_g = Some(0.);
            self.on_t = 0.;
        } else if kph < LOW_OFF_KPH {
            self.held = "stopped";
            self.on_t = 0.;
        } else if !self.on && kph < LOW_ON_KPH {
            target_g = Some(0.);
        } else {
            self.on = true;
            if !measured {
                self.held = "lines";
                self.lost_t += dt;
                self.on_t = 0.;
                if self.lost_t > LOW_LOST_S {
                    target_g = Some(0.);
                }
            } else if !geo.as_ref().is_some_and(|g| g.3) {
                target_g = Some(0.);
                self.lost_t = 0.;
                self.on_t = 0.;
            } else {
                target_g = Some(1.);
                self.lost_t = 0.;
                self.on_t += dt;
            }
        }
        if let Some(target) = target_g {
            let ramp = if self.held == "lines" && target == 0. {
                LOW_LOST_RAMP_S
            } else {
                LOW_RAMP_S
            };
            if target > self.g {
                self.g = (self.g + dt / LOW_RAMP_S).min(1.);
            } else if target < self.g {
                self.g = (self.g - dt / ramp).max(0.);
                if self.g < 1e-9 {
                    self.g = 0.;
                }
            }
        }
        // outer sides on the shifted target
        let outside = if finite && (sample.model_curvature * v * v).abs() > OUTSIDE_CURVE_ACCEL {
            -sample.model_curvature.signum()
        } else {
            0.
        };
        if let Some(g) = &geo {
            let p = g.4; // model path point - lane centre at the lookahead (+ right)
            self.p_last = Some(p);
            self.p_f = Some(match self.p_f {
                None => p,
                Some(previous) => previous + (p - previous) * (dt / LOW_CLAMP_TAU_S).min(1.),
            });
        }
        if let Some(pf) = self.p_f {
            if s_t > 0. && pf - s_t < 0. {
                // the target moved left past the centre: left is always an outer side
                s_t = pf.max(0.);
                self.clamped = -1;
            } else if s_t < 0. && outside > 0. && pf - s_t > 0. {
                // moved right past the centre to a right outside (left curve)
                s_t = pf.min(0.);
                self.clamped = 1;
            }
        }
        let step = LOW_SHIFT_RATE * dt;
        let used = self.s_use.unwrap_or(0.);
        let mut s_use = used + (s_t - used).clamp(-step, step);
        if let Some(pf) = self.p_f {
            if s_use > 0. && pf - s_use < 0. {
                s_use = pf.max(0.);
                self.clamped = -1;
            } else if s_use < 0. && outside > 0. && pf - s_use > 0. {
                s_use = pf.min(0.);
                self.clamped = 1;
            }
        }
        self.s_use = Some(s_use);
        // learn
        let rc = if measured {
            road_curvature(sample)
        } else {
            None
        };
        let lo_ok = kph >= LOW_LEARN_KPH_MIN && kph < LOW_LEARN_KPH_MAX;
        if measured
            && geo.as_ref().is_some_and(|g| g.3)
            && !blocked
            && lo_ok
            && self.on
            && target_g == Some(1.)
            && self.on_t >= LOW_LEARN_DELAY_S
            && rc.is_some_and(|rc| rc.abs() <= LOW_ROAD_CURVATURE_MAX)
            && self.e0.is_some()
        {
            let e = self.e0.unwrap_or(0.);
            let w = band_weights(&self.bands, kph);
            for k in 0..w.len() {
                let wk = w[k];
                if wk <= 0. {
                    continue;
                }
                let mut t_k = self.t_learn;
                if self.t_grow {
                    t_k = (LOW_T_GROW_BASE_S + LOW_T_GROW_GAIN * self.n[k])
                        .clamp(LOW_T_GROW_BASE_S, LOW_T_GROW_MAX_S);
                }
                let ds = wk * dt / t_k * e;
                if (self.clamped == -1 && ds > 0.) || (self.clamped == 1 && ds < 0.) {
                    continue; // no growth toward an outer side the shift is held at
                }
                self.s[k] = (self.s[k] + ds).clamp(-LOW_SHIFT_MAX, LOW_SHIFT_MAX);
                self.n[k] += wk * dt;
            }
            self.learning = true;
        }
        self.at_cap = self.s.iter().any(|x| x.abs() >= LOW_SHIFT_MAX - 1e-9);
        let h = self.handover(kph);
        if self.g <= 0. || h <= 0. || s_use == 0. {
            self.dk = 0.;
            return 0.;
        }
        let look = lookahead(v);
        self.dk = -2. * self.g * h * s_use / (look * look);
        self.dk
    }
}

/// The saved record: what was learned, for one car and one model key.
pub fn learned_values(record: &Value, car: &str, key: &str) -> Option<([f64; 3], [f64; 3])> {
    let object = record.as_object()?;
    if object.get("version")?.as_i64()? != LEARNED_VERSION
        || object.get("carFingerprint")?.as_str()? != car
        || object.get("modelKey")?.as_str()? != key
    {
        return None;
    }
    let s_array = object.get("s")?.as_array()?;
    let n_array = object.get("n")?.as_array()?;
    if s_array.len() != 3 || n_array.len() != 3 {
        return None;
    }
    let mut s = [0.; 3];
    let mut n = [0.; 3];
    for i in 0..3 {
        let sv = s_array[i].as_f64()?;
        let nv = n_array[i].as_f64()?;
        if !sv.is_finite() || sv.abs() > LOW_SHIFT_MAX || !nv.is_finite() || nv < 0. {
            return None;
        }
        s[i] = sv;
        n[i] = nv;
    }
    Some((s, n))
}

/// The Kova lane centering (`LaneCentering` in the Python source): the above
/// 30 km/h correction plus the below 30 km/h learner.
pub struct LaneCentering {
    dt: f64,
    setting_on: bool,
    low_on: bool,
    centering: Centering,
    steer_hold_frames: u32,
    change_hold_frames: u32,
    steer_hold: u32,
    change_hold: u32,
    pub state: State,
    accel: f64,
    pub reason: &'static str,
    cond_reason: &'static str,
    learner: LowLearner,
    low_dk: f64,
    shape_ok: bool,
    car: Option<String>,
    model_key: Option<String>,
    save_frames: u32,
    save_every: u32,
    was_lat: bool,
    saved_text: Option<String>,
    pending_save: Option<String>,
}

impl LaneCentering {
    /// Kova mode: the setting is on and the low-speed learner on.
    pub fn new(dt: f64) -> Self {
        Self {
            dt,
            setting_on: true,
            low_on: true,
            centering: Centering::new(dt),
            steer_hold_frames: (DRIVER_STEER_HOLD_S / dt).round() as u32,
            change_hold_frames: (LANE_CHANGE_HOLD_S / dt).round() as u32,
            steer_hold: 0,
            change_hold: 0,
            state: State::Idle,
            accel: 0.,
            reason: "",
            cond_reason: "",
            learner: LowLearner::new(dt),
            low_dk: 0.,
            shape_ok: true,
            car: None,
            model_key: None,
            save_frames: 0,
            save_every: (LOW_SAVE_S / dt).round() as u32,
            was_lat: false,
            saved_text: None,
            pending_save: None,
        }
    }

    /// `KovaLaneCentering`: the above 30 km/h centring. Off stops only that
    /// correction; the low-speed centring (`set_low`) runs on its own.
    pub fn set_centering_on(&mut self, on: bool) {
        if !on && self.setting_on {
            self.centering = Centering::new(self.dt);
            self.accel = 0.;
            self.steer_hold = 0;
            self.change_hold = 0;
        }
        self.setting_on = on;
    }

    pub fn centering_on(&self) -> bool {
        self.setting_on
    }

    /// `KovaLowSpeedCentering`: the below 30 km/h learned centring. Off stops
    /// only that correction; what was learned stays.
    pub fn set_low(&mut self, on: bool) {
        if !on && self.low_on {
            self.learner.disengage();
            self.low_dk = 0.;
        }
        self.low_on = on;
    }

    pub fn low_active(&self) -> bool {
        self.low_on && self.model_key.is_some()
    }

    /// The car fingerprint and the model key what was learned belongs to.
    /// A new key saves nothing in this crate and starts from 0 unless
    /// `restore_learned` gives a record for it.
    pub fn set_model(&mut self, car: &str, key: &str) {
        if self.car.as_deref() == Some(car) && self.model_key.as_deref() == Some(key) {
            return;
        }
        self.car = Some(car.to_owned());
        self.model_key = Some(key.to_owned());
        self.learner = LowLearner::new(self.dt);
        self.low_dk = 0.;
        self.save_frames = 0;
        self.saved_text = None;
    }

    /// Loads `KovaLaneCenteringLearned` JSON for the current car and model key.
    pub fn restore_learned(&mut self, text: &str) {
        let Ok(record) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let (Some(car), Some(key)) = (self.car.as_deref(), self.model_key.as_deref()) else {
            return;
        };
        if let Some((s, n)) = learned_values(&record, car, key) {
            self.learner = LowLearner::with_values(self.dt, s, n);
            self.saved_text = Some(text.trim().to_owned());
        }
    }

    /// `SteeringLearnReset`: start the low-speed learner from zero again
    /// (same car and model key), forgetting what the stored text held.
    pub fn clear_learned(&mut self) {
        self.learner = LowLearner::new(self.dt);
        self.low_dk = 0.;
        self.save_frames = 0;
        self.saved_text = None;
    }

    /// `LEARNED_PARAM` JSON (None: low-speed learner off or no model key).
    pub fn learned_json(&self) -> Option<String> {
        if !self.low_on {
            return None;
        }
        let key = self.model_key.as_deref()?;
        let car = self.car.as_deref()?;
        let s = self.learner.s();
        let n = self.learner.n();
        Some(
            json!({
                "version": LEARNED_VERSION,
                "carFingerprint": car,
                "modelKey": key,
                "s": [s[0], s[1], s[2]],
                "n": [n[0], n[1], n[2]],
            })
            .to_string(),
        )
    }

    /// Every frame the low-speed learner runs: true when this frame should
    /// save (every minute, and when steering ends), only if anything changed.
    pub fn store_tick(&mut self, lat_active: bool) -> Option<String> {
        self.save_frames += 1;
        let due = self.save_frames >= self.save_every || (self.was_lat && !lat_active);
        self.was_lat = lat_active;
        if !due {
            return None;
        }
        self.save_frames = 0;
        let text = self.learned_json()?;
        if self.saved_text.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.saved_text = Some(text.clone());
        Some(text)
    }

    pub fn set_shape_ok(&mut self, ok: bool) {
        self.shape_ok = ok;
    }

    /// Steering off (latActive false): the above-30 centring resets as in the
    /// Python `step_base`, the low-speed learner disengages, the holds clear.
    /// What the learner learned stays.
    pub fn reset(&mut self) {
        self.centering = Centering::new(self.dt);
        self.accel = 0.;
        self.low_dk = 0.;
        self.learner.disengage();
        self.steer_hold = 0;
        self.change_hold = 0;
        self.cond_reason = "";
        self.reason = if self.setting_on { "lat" } else { "off" };
        self.state = if self.setting_on || self.low_active() {
            State::Idle
        } else {
            State::Off
        };
    }

    fn condition_reason(
        &self,
        i: &Inputs<'_>,
        change_held: bool,
        steer_held: bool,
    ) -> &'static str {
        if i.returning {
            return "returning";
        }
        if i.lane_change || i.auto_lane_change {
            return "lane_change";
        }
        if i.driver_blinker {
            return "blinker";
        }
        if i.nav_turn_signal {
            return "nav_turn_signal";
        }
        if i.desire >= DESIRE_MIN {
            return "desire";
        }
        if change_held {
            return "lane_change_hold";
        }
        if i.steering_pressed {
            return "steering";
        }
        if steer_held {
            return "steering_hold";
        }
        ""
    }

    /// The Kova condition that blocks the correction this frame ("" none),
    /// with the holds after it.
    fn block_reason(&mut self, i: &Inputs<'_>) -> &'static str {
        let mut steer_held = false;
        if i.steering_pressed {
            self.steer_hold = self.steer_hold_frames;
        } else if self.steer_hold > 0 {
            self.steer_hold -= 1;
            steer_held = true;
        }
        let change = i.driver_blinker
            || i.lane_change
            || i.auto_lane_change
            || i.returning
            || i.nav_turn_signal
            || i.desire >= DESIRE_MIN;
        let mut change_held = false;
        if change {
            self.change_hold = self.change_hold_frames;
        } else if self.change_hold > 0 {
            self.change_hold -= 1;
            change_held = true;
        }
        self.cond_reason = self.condition_reason(i, change_held, steer_held);
        if !self.setting_on {
            return "off";
        }
        if !i.lat_active {
            return "lat";
        }
        self.cond_reason
    }

    /// Curvature to add to the model's this frame.
    pub fn step(&mut self, i: &Inputs<'_>) -> f64 {
        let base = self.step_base(i);
        if !self.low_active() {
            return base;
        }
        let out = self.step_low(i, base);
        if let Some(text) = self.store_tick(i.lat_active) {
            // The caller may persist it (Param KovaLaneCenteringLearned).
            self.pending_save = Some(text);
        }
        out
    }

    fn step_base(&mut self, i: &Inputs<'_>) -> f64 {
        self.reason = self.block_reason(i);
        if !self.setting_on || !i.lat_active {
            self.centering = Centering::new(self.dt);
            self.accel = 0.;
            self.state = if !self.setting_on && !self.low_active() {
                State::Off
            } else {
                State::Idle
            };
            return 0.;
        }
        let sample = Sample {
            strength: 1.0,
            allowed: self.reason.is_empty(),
            speed: i.speed,
            model_curvature: i.model_curvature,
            lane_x: i.lane_x,
            left_y: i.left_y,
            right_y: i.right_y,
            left_prob: i.left_prob,
            right_prob: i.right_prob,
            path_x: i.path_x,
            path_y: i.path_y,
            sure_held: false,
        };
        let correction = self.centering.update(&sample);
        if !correction.is_finite() {
            self.centering = Centering::new(self.dt);
            self.accel = 0.;
            self.state = State::Idle;
            return 0.;
        }
        self.accel = correction * i.speed.max(MIN_SPEED).powi(2);
        if self.centering.acting && self.centering.blend > 0. {
            self.state = State::Active;
        } else if self.centering.blend > 0. {
            self.state = State::Fading;
        } else {
            self.state = State::Idle;
        }
        correction
    }

    fn step_low(&mut self, i: &Inputs<'_>, base: f64) -> f64 {
        if !i.lat_active {
            self.learner.disengage();
            self.low_dk = 0.;
            return base;
        }
        let sample = Sample {
            strength: 1.0,
            allowed: true,
            speed: i.speed,
            model_curvature: i.model_curvature,
            lane_x: i.lane_x,
            left_y: i.left_y,
            right_y: i.right_y,
            left_prob: i.left_prob,
            right_prob: i.right_prob,
            path_x: i.path_x,
            path_y: i.path_y,
            sure_held: false,
        };
        let blocked = !self.cond_reason.is_empty();
        let mut dk = self.learner.update(&sample, blocked, self.shape_ok);
        if !dk.is_finite() {
            self.learner.disengage();
            dk = 0.;
        }
        self.low_dk = dk;
        if dk == 0. {
            return base;
        }
        if self.learner.g > 0. {
            self.state = State::Active;
        }
        base + dk
    }

    /// `LaneCentering.accel`: lateral acceleration added this frame (m/s²).
    pub fn accel(&self) -> f64 {
        self.accel
    }
    /// `LaneCentering.low_dk`: curvature the low-speed learner added.
    pub fn low_dk(&self) -> f64 {
        self.low_dk
    }
    pub fn learner(&self) -> &LowLearner {
        &self.learner
    }
    pub fn reason(&self) -> &'static str {
        self.reason
    }
    /// Take the latest learned JSON the caller should persist, if any.
    pub fn take_pending_save(&mut self) -> Option<String> {
        self.pending_save.take()
    }
}

/// `corrected_curvature`: model curvature plus the correction; untouched with none.
pub fn corrected_curvature(model_curvature: f64, correction: f64) -> f64 {
    if correction == 0. {
        model_curvature
    } else {
        model_curvature + correction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XS: [f64; 33] = {
        let mut xs = [0.; 33];
        let mut i = 0;
        while i < 33 {
            xs[i] = 192. * (i as f64 / 32.) * (i as f64 / 32.);
            i += 1;
        }
        xs
    };

    struct Geometry {
        left: [f64; 33],
        right: [f64; 33],
        path: [f64; 33],
    }

    /// Straight lane 3.5 m wide whose centre is `centre` m (+ right) of the
    /// car, with the model's path `path` m (+ right) of the car everywhere.
    fn straight(centre: f64, path: f64) -> Geometry {
        Geometry {
            left: XS.map(|_| centre - 1.75),
            right: XS.map(|_| centre + 1.75),
            path: XS.map(|_| path),
        }
    }

    fn inputs<'a>(speed: f64, geo: &'a Geometry) -> Inputs<'a> {
        Inputs {
            lat_active: true,
            speed,
            steering_pressed: false,
            driver_blinker: false,
            lane_change: false,
            auto_lane_change: false,
            returning: false,
            nav_turn_signal: false,
            desire: 0.,
            model_curvature: 0.,
            lane_x: &XS,
            left_y: &geo.left,
            right_y: &geo.right,
            left_prob: 0.9,
            right_prob: 0.9,
            path_x: &XS,
            path_y: &geo.path,
            shape_ok: true,
        }
    }

    fn with_model(mut c: LaneCentering, car: &str, key: &str) -> LaneCentering {
        c.set_model(car, key);
        c
    }

    fn settle(c: &mut LaneCentering, i: &Inputs<'_>, steps: usize) -> f64 {
        let mut out = 0.;
        for _ in 0..steps {
            out = c.step(i);
        }
        out
    }

    #[test]
    fn steers_toward_the_lane_centre_above_30_kph() {
        // Lane centre 0.19 m right of the path: curvature + right, as carrot.
        let geo = straight(0.19, 0.);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let i = inputs(70. / 3.6, &geo);
        let correction = settle(&mut c, &i, 300);
        assert!(correction > 0., "{correction}");
        // 2 s lookahead at 70 km/h: 2 × 0.19 / 2² ≈ 0.095 m/s²
        assert!((0.09..0.12).contains(&c.accel()), "{}", c.accel());
        assert_eq!(c.state, State::Active);
    }

    #[test]
    fn does_nothing_at_low_speed_or_off_centreline_beyond_the_limit() {
        let geo = straight(0.19, 0.);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        // 20 km/h: the above-30 correction is off.
        let slow = inputs(20. / 3.6, &geo);
        assert_eq!(settle(&mut c, &slow, 50), 0.);
        // Huge path offset (1.4 m on a straight, not confident lines): no correction.
        let far = straight(1.4, 0.);
        let i = inputs(60. / 3.6, &far);
        assert_eq!(settle(&mut c, &i, 300), 0.);
    }

    #[test]
    fn holds_off_while_the_driver_steers_and_for_one_second_after() {
        let geo = straight(0.19, 0.);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let mut i = inputs(70. / 3.6, &geo);
        settle(&mut c, &i, 300);
        assert!(c.accel() > 0.);
        i.steering_pressed = true;
        // The correction ramps out over 0.5 s (KovaPilot), then stays 0.
        for _ in 0..51 {
            c.step(&i);
        }
        for _ in 0..49 {
            assert_eq!(c.step(&i), 0., "{}", c.reason());
        }
        assert_eq!(c.reason(), "steering");
        i.steering_pressed = false;
        // still held for 100 frames (1 s) after the last pressed frame
        for _ in 0..99 {
            assert_eq!(c.step(&i), 0., "{}", c.reason());
        }
        assert_eq!(c.reason(), "steering_hold");
        assert_eq!(c.step(&i), 0.);
        // then it fades back in
        let mut last = 0.;
        for _ in 0..200 {
            last = c.step(&i);
        }
        assert!(last > 0., "{last}");
    }

    #[test]
    fn a_turn_signal_or_lane_change_blocks_for_two_seconds() {
        let geo = straight(0.19, 0.);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let mut i = inputs(70. / 3.6, &geo);
        settle(&mut c, &i, 300);
        i.driver_blinker = true;
        c.step(&i);
        i.driver_blinker = false;
        // 2 s = 200 frames held (the correction fades out over the first 0.5 s)
        let mut last = 0.;
        for n in 0..200 {
            last = c.step(&i);
            if n >= 50 {
                assert_eq!(last, 0., "frame {n}: {}", c.reason());
            }
        }
        assert_eq!(last, 0.);
        assert_eq!(c.reason(), "lane_change_hold");
        // the next frame is free to centre again
        for _ in 0..300 {
            last = c.step(&i);
        }
        assert!(last > 0., "{last}");
    }

    #[test]
    fn never_keeps_pulling_the_car_further_past_the_centre_on_its_left() {
        // Centre 0.45 m right of the car (car is LEFT of the centre, the centre
        // line side): a correction toward the centre would go right (+), which is
        // allowed. Now centre is 0.45 m LEFT of the car (car right of centre), a
        // right-pulling correction (the car is outside) is cut at once.
        let geo = straight(-0.45, -0.25);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let i = inputs(70. / 3.6, &geo);
        // centre is left of the path → correction is negative (left, away from
        // the centre): car is right of the centre, so toward-the-right is cut.
        let correction = settle(&mut c, &i, 300);
        assert!(correction <= 0., "{correction}");
        assert_eq!(c.centering.cut, false);
        // The car is LEFT of the centre (centre 0.45 m right of the car, the
        // centre line side) and the model path is even further right (0.75 m):
        // the pursuit asks to go left (+ in this geometry is right, so path
        // offset = 0.45 - 0.75 < 0 → left). KOVA cuts a correction toward
        // that side to 0 at once.
        let geo = straight(0.45, 0.75);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let i = inputs(70. / 3.6, &geo);
        let correction = settle(&mut c, &i, 300);
        assert_eq!(correction, 0., "{correction}");
        assert!(c.centering.cut, "cut flag");
    }

    // ---- low-speed learner ----

    // Small speeds for a straight test: 20 km/h, centre 0.2 m right of the car
    // (the car stays right? + here means centre right; e0 = -centre, so a car
    // right of centre has centre negative and e0 positive → s grows +).
    fn low_speed_centre_minus() -> Geometry {
        // centre -0.2 m (LEFT of car, + right convention) and the model path on
        // the centre line (0.2 m right of the centre): the car stays 0.2 m
        // right of the centre → e0 = +0.2 → s grows + (target moves left).
        straight(-0.2, 0.0)
    }

    #[test]
    fn below_30_kph_the_learner_learns_where_the_car_stays_and_adds_a_left_shift() {
        let geo = low_speed_centre_minus();
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        let i = inputs(20. / 3.6, &geo);
        // 3 s delay, then learning at ~60 s time constant: 60 s → ~63% of 0.2
        let steps = 100 * (3 + 120);
        let correction = settle(&mut c, &i, steps);
        let s = c.learner().s();
        assert!(s[1] > 0.05, "{s:?}");
        assert!(s[1] <= LOW_SHIFT_MAX + 1e-12);
        // shift target moves the target left: dk = -2*g*h*s_use/L² < 0
        assert!(correction < 0., "{correction}");
        assert!(c.learner().learning || c.learner().gain() > 0.);
        // at 30 km/h the low-speed part hands over completely: 0 from 30
        let fast = inputs(30. / 3.6, &geo);
        let sample = Sample {
            strength: 1.0,
            allowed: true,
            speed: fast.speed,
            model_curvature: 0.,
            lane_x: &XS,
            left_y: &geo.left,
            right_y: &geo.right,
            left_prob: 0.9,
            right_prob: 0.9,
            path_x: &XS,
            path_y: &geo.path,
            sure_held: false,
        };
        let mut learner = LowLearner::with_values(DT_DEFAULT, c.learner().s(), c.learner().n());
        assert_eq!(learner.update(&sample, false, true), 0.);
    }

    #[test]
    fn learned_values_are_only_kept_for_the_same_car_and_model() {
        let geo = low_speed_centre_minus();
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "modelA");
        let i = inputs(20. / 3.6, &geo);
        for _ in 0..2000 {
            c.step(&i);
        }
        let text = c.learned_json().unwrap();
        assert!(text.contains("KIA_K9") && text.contains("modelA"));
        let record: Value = serde_json::from_str(&text).unwrap();
        assert!(learned_values(&record, "KIA_K9", "modelA").is_some());
        assert!(learned_values(&record, "KIA_K9", "modelB").is_none());
        assert!(learned_values(&record, "IONIQ_5", "modelA").is_none());
        let mut other = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "modelB");
        other.restore_learned(&text);
        assert_eq!(other.learner().s(), [0.; 3]);
        let mut same = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "modelA");
        same.restore_learned(&text);
        assert_eq!(same.learner().s(), c.learner().s());
    }

    #[test]
    fn the_centring_switch_off_keeps_only_the_low_speed_learner() {
        let geo = straight(0.19, 0.);
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        c.set_centering_on(false);
        assert!(!c.centering_on());
        // 70 km/h with the switch off: no above-30 correction, and the learner
        // has nothing above 30 km/h either.
        let fast = inputs(70. / 3.6, &geo);
        assert_eq!(settle(&mut c, &fast, 300), 0.);
        assert_eq!(c.low_dk(), 0.);
        // The low-speed learner still learns and corrects with the switch off.
        let low = low_speed_centre_minus();
        let slow = inputs(20. / 3.6, &low);
        let correction = settle(&mut c, &slow, 100 * 60);
        assert!(c.learner().s()[1] > 0., "{:?}", c.learner().s());
        assert!(correction < 0., "{correction}");
        // Back on, the above-30 centring runs again.
        c.set_centering_on(true);
        assert!(c.centering_on());
        let correction = settle(&mut c, &fast, 300);
        assert!(correction > 0., "{correction}");
    }

    #[test]
    fn the_low_speed_switch_off_keeps_only_the_above_30_centring() {
        let geo = low_speed_centre_minus();
        let mut c = with_model(LaneCentering::new(DT_DEFAULT), "KIA_K9", "model");
        c.set_low(false);
        assert!(!c.low_active());
        // 20 km/h with the learner off: nothing learns, nothing corrects.
        let slow = inputs(20. / 3.6, &geo);
        assert_eq!(settle(&mut c, &slow, 2000), 0.);
        assert_eq!(c.learner().s(), [0.; 3]);
        assert!(c.learned_json().is_none());
        assert!(c.take_pending_save().is_none());
        // The above-30 centring still runs at 70 km/h.
        let fast = straight(0.19, 0.);
        let i = inputs(70. / 3.6, &fast);
        assert!(settle(&mut c, &i, 300) > 0.);
        assert_eq!(c.state, State::Active);
    }

    #[test]
    fn without_a_model_key_the_low_speed_learner_is_off() {
        let geo = low_speed_centre_minus();
        let mut c = LaneCentering::new(DT_DEFAULT);
        let i = inputs(20. / 3.6, &geo);
        for _ in 0..500 {
            assert_eq!(c.step(&i), 0.);
        }
        assert_eq!(c.learner().s(), [0.; 3]);
        assert!(c.learned_json().is_none());
    }

    #[test]
    fn band_weights_interpolate_linearly() {
        let w = band_weights(&LOW_BANDS_KPH, 11.25);
        assert!((w[0] - 0.5).abs() < 1e-12 && (w[1] - 0.5).abs() < 1e-12);
        assert_eq!(band_weights(&LOW_BANDS_KPH, 3.), [1., 0., 0.]);
        assert_eq!(band_weights(&LOW_BANDS_KPH, 40.), [0., 0., 1.]);
    }

    #[test]
    fn a_bend_learns_a_curvature_and_a_straight_fit_is_zero() {
        // A 300 m radius bend: centre y = x²/(2*300) → curvature 1/300.
        let mut left = [0.; 33];
        let mut right = [0.; 33];
        for i in 0..33 {
            let x = XS[i];
            let centre = x * x / 600.;
            left[i] = centre - 1.75;
            right[i] = centre + 1.75;
        }
        let sample = Sample {
            strength: 1.0,
            allowed: true,
            speed: 15. / 3.6,
            model_curvature: 0.,
            lane_x: &XS,
            left_y: &left,
            right_y: &right,
            left_prob: 0.9,
            right_prob: 0.9,
            path_x: &XS,
            path_y: &left,
            sure_held: false,
        };
        let rc = road_curvature(&sample).unwrap();
        assert!((rc - 1. / 300.).abs() < 2e-4, "{rc}");
        let geo = straight(0., 0.);
        let flat = Sample {
            strength: 1.0,
            allowed: true,
            speed: 15. / 3.6,
            model_curvature: 0.,
            lane_x: &XS,
            left_y: &geo.left,
            right_y: &geo.right,
            left_prob: 0.9,
            right_prob: 0.9,
            path_x: &XS,
            path_y: &geo.path,
            sure_held: false,
        };
        assert!(road_curvature(&flat).unwrap().abs() < 1e-9);
    }

    /// A 10 s model path on a circle of radius `radius` m (+ right) at
    /// `speed` m/s, on the time grid 10*(i/32)² (KOVA kova_rampinA_1224).
    fn ramp_path(radius: f64, speed: f64) -> ([f64; 33], [f64; 33]) {
        let mut x = [0.; 33];
        let mut y = [0.; 33];
        for i in 0..33 {
            let t = 10. * (i as f64 / 32.).powi(2);
            let theta = speed * t / radius;
            x[i] = radius * theta.sin();
            y[i] = radius * (1. - theta.cos());
        }
        (x, y)
    }

    #[test]
    fn a_ramp_path_that_turns_back_finds_its_lookahead_before_the_turn() {
        // 60 m radius at 40 km/h: the 10 s path bends past 90° so x turns
        // back near the end, but the 22.2 m lookahead is before the turn.
        let speed = 40. / 3.6;
        let radius = 60.;
        let (path_x, path_y) = ramp_path(radius, speed);
        assert!(path_x.windows(2).any(|w| w[1] <= w[0]));
        let end = turn_back_end(&path_x, &path_y).expect("a turned-back path");
        assert!(end >= 1 && end < 32, "{end}");
        let mut left = [0.; 33];
        let mut right = [0.; 33];
        for i in 0..33 {
            let c = radius - (radius * radius - XS[i] * XS[i]).max(0.).sqrt();
            left[i] = c - 1.75;
            right[i] = c + 1.75;
        }
        let sample = Sample {
            strength: 1.,
            allowed: true,
            speed,
            model_curvature: 1. / radius,
            lane_x: &XS,
            left_y: &left,
            right_y: &right,
            left_prob: 0.9,
            right_prob: 0.9,
            path_x: &path_x,
            path_y: &path_y,
            sure_held: false,
        };
        let look = lookahead(speed);
        assert!(
            look < path_x[end],
            "lookahead {look} past the turn {}",
            path_x[end]
        );
        // The old path_at refused the whole path; path_ahead finds the point.
        assert!(path_at(&sample, look).is_none());
        let point = path_ahead(&sample, look).expect("a point before the turn");
        assert!(point.is_finite());
        assert!(offsets(&sample).is_some());
    }

    #[test]
    fn a_turned_back_part_shorter_than_the_lookahead_gives_none() {
        // 20 m radius at 40 km/h: x turns back at 20 m, before the 22.2 m lookahead.
        let (path_x, path_y) = ramp_path(20., 40. / 3.6);
        let end = turn_back_end(&path_x, &path_y).expect("a turned-back path");
        let (x, y) = (&path_x[..=end], &path_y[..=end]);
        assert!(at(x, y, 22.2).is_none(), "beyond the part before the turn");
        assert!(at(x, y, 10.).is_some());
    }

    #[test]
    fn a_path_that_does_not_turn_back_is_as_before() {
        // Straight, and a gentle 300 m bend: no turn-back, same point as path_at.
        for (radius, speed) in [(f64::INFINITY, 40. / 3.6), (300., 40. / 3.6)] {
            let (path_x, path_y) = if radius.is_finite() {
                ramp_path(radius, speed)
            } else {
                let mut x = [0.; 33];
                let y = [0.; 33];
                for i in 0..33 {
                    x[i] = speed * 10. * (i as f64 / 32.).powi(2);
                }
                (x, y)
            };
            assert!(turn_back_end(&path_x, &path_y).is_none(), "{radius}");
            let sample = Sample {
                strength: 1.,
                allowed: true,
                speed,
                model_curvature: if radius.is_finite() { 1. / radius } else { 0. },
                lane_x: &XS,
                left_y: &XS.map(|_| -1.75),
                right_y: &XS.map(|_| 1.75),
                left_prob: 0.9,
                right_prob: 0.9,
                path_x: &path_x,
                path_y: &path_y,
                sure_held: false,
            };
            let look = lookahead(speed);
            assert_eq!(path_ahead(&sample, look), path_at(&sample, look));
        }
    }

    #[test]
    fn a_stop_or_wobble_ahead_is_not_a_turn_back() {
        // The path slows to a stop at 3 s then wobbles ±0.05 m in x: dx stops
        // but the step is too short to be a turn-back.
        let speed = 40. / 3.6;
        let t_stop = 3.;
        let mut x = [0.; 33];
        let mut y = [0.; 33];
        for i in 0..33 {
            let t = (10. * (i as f64 / 32.).powi(2)).min(t_stop);
            x[i] = speed * t - speed * t * t / (2. * t_stop);
            let sign = if i % 2 == 0 { 1. } else { -1. };
            if 10. * (i as f64 / 32.).powi(2) > t_stop {
                x[i] += 0.05 * sign;
                y[i] += 0.05 * sign;
            }
        }
        assert!(x[0..33].windows(2).any(|w| w[1] <= w[0]));
        assert!(turn_back_end(&x, &y).is_none());
    }

    fn sample<'a>(
        geo: &'a Geometry,
        speed: f64,
        curvature: f64,
        left_prob: f64,
        right_prob: f64,
    ) -> Sample<'a> {
        Sample {
            strength: 1.,
            allowed: true,
            speed,
            model_curvature: curvature,
            lane_x: &XS,
            left_y: &geo.left,
            right_y: &geo.right,
            left_prob,
            right_prob,
            path_x: &XS,
            path_y: &geo.path,
            sure_held: false,
        }
    }

    #[test]
    fn a_faint_outer_line_in_a_curve_counts_as_sure() {
        // Right curve, radius 55 m at 43 km/h (outside lateral acceleration).
        let geo = straight(0., 0.);
        let speed = 43. / 3.6;
        let curvature = 1. / 55.;
        let faint = sample(&geo, speed, curvature, 0.33, 0.91);
        assert!(outer_line_faint(&faint));
        assert!(offsets(&faint).is_some());
        // Left curve: the left is the inner line.
        let mirror = sample(&geo, speed, -curvature, 0.91, 0.33);
        assert!(outer_line_faint(&mirror));
        assert!(offsets(&mirror).is_some());
        // Outer line too faint (under 0.2), inner line too faint, lane too
        // wide, and a straight road stay blocked.
        assert!(!outer_line_faint(&sample(
            &geo, speed, curvature, 0.19, 0.91
        )));
        assert!(offsets(&sample(&geo, speed, curvature, 0.19, 0.91)).is_none());
        assert!(!outer_line_faint(&sample(
            &geo, speed, curvature, 0.33, 0.5
        )));
        let wide = Geometry {
            left: XS.map(|_| -2.0),
            right: XS.map(|_| 2.0),
            path: XS.map(|_| 0.),
        };
        assert!(!outer_line_faint(&sample(
            &wide, speed, curvature, 0.33, 0.91
        )));
        assert!(!outer_line_faint(&sample(&geo, speed, 0., 0.33, 0.91)));
    }

    #[test]
    fn the_outer_cut_ramps_down_over_half_a_second() {
        let dt = 0.05; // 10 frames = CUT_RAMP_S
        let mut c = Centering::new(dt);
        let ok = straight(0.45, 0.45);
        let build = sample(&ok, 43. / 3.6, 0., 0.9, 0.9);
        for _ in 0..60 {
            c.update(&build);
        }
        let before = c.accel;
        assert!(before > 0. && !c.cut, "{before}");
        // The car is now past the centre to the right while a rightward pull
        // is still asked: the cut starts from the frame before's force.
        let outside = straight(-0.30, -0.75);
        // A left curve (outer side right) with the car right of the centre.
        let cut = sample(&outside, 43. / 3.6, -1. / 70., 0.9, 0.9);
        let mut levels = Vec::new();
        for _ in 0..10 {
            c.update(&cut);
            levels.push(c.accel);
        }
        assert!(
            (levels[0] - 0.9 * before).abs() < 1e-9,
            "{levels:?} from {before}"
        );
        assert!(
            levels.windows(2).all(|w| w[1] <= w[0] + 1e-12),
            "{levels:?}"
        );
        assert_eq!(levels[9], 0., "{levels:?}");
        assert!(c.cut);
        // Back on the centre side the pull comes back from 0.
        for _ in 0..100 {
            c.update(&build);
        }
        assert!(!c.cut);
        assert!(c.accel > 0., "{}", c.accel);
    }

    #[test]
    fn both_lines_sure_has_a_hysteresis() {
        let geo = straight(0., 0.);
        let speed = 43. / 3.6;
        let curve = 1. / 70.; // above the 80 m limit, inside the 50 m one
        let both = sample(&geo, speed, curve, 0.9, 0.9);
        let held = sample(&geo, speed, curve, 0.55, 0.55);
        let dropped = sample(&geo, speed, curve, 0.45, 0.45);
        assert!(lines_sure(&both, false));
        assert!(!lines_sure(&held, false));
        assert!(lines_sure(&held, true));
        assert!(!lines_sure(&dropped, true));
        let nan = sample(&geo, speed, curve, f64::NAN, 0.9);
        assert!(!lines_sure(&nan, true));
        let mut c = Centering::new(DT_DEFAULT);
        c.update(&both);
        assert!(c.lines_sure && c.acting);
        c.update(&held);
        assert!(c.lines_sure && c.acting, "held sure");
        let mut fresh = Centering::new(DT_DEFAULT);
        fresh.update(&held);
        assert!(!fresh.lines_sure && !fresh.acting);
        c.update(&dropped);
        assert!(!c.lines_sure && !c.acting);
        // offsets() itself counts a held sample sure.
        let mut held_sample = held;
        held_sample.sure_held = true;
        assert!(offsets(&held_sample).is_some());
        assert!(offsets(&held).is_none());
    }
}
