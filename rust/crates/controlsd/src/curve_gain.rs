//! Curve curvature gain for normal and high-speed bends (`CurveCurvGain`, %,
//! 100 = off, 120 = 1.2x).
//!
//! `turn_gain` covers intersection turns up to 32 km/h and leaves everything
//! faster to the model. Where the model's request falls a little short of the
//! road in a long bend, drivers keep adding steering part-way through it, so
//! this is the same scaling one speed band up. It is opt-in (100 = off): the K9
//! audits so far followed high-speed curves closely and the driver-held turns
//! were the slow ones, and scaling curvature at speed is felt in the wheel. Its
//! speed band starts exactly where `turn_gain` ends (32 km/h), so the two
//! never overlap.
//!
//! The gain applies only in laneless driving, to the curvature `turn_gain`
//! leaves: nothing at or below `V_ON` (32 km/h), fully from `V_FULL`
//! (45 km/h), and only once the request is past `K_ON` (radius 1.7 km),
//! reaching full strength at `K_FULL` (radius 560 m), so a straight road and a
//! slight bend are untouched. Any of those gates, the driver taking the wheel,
//! a lane change running or starting (`JetlinkLaneChangeBoost` scales that move
//! itself), an ATC turn or an unusable input drops the gain at once; inside a
//! bend it is held in lateral acceleration, so it changes at most `RATE` per
//! second and never exceeds `ACCEL_MAX` however the speed moves, and a request
//! that reverses drops the old gain instead of steering against the bend.
//! `clip_curvature` and the car's steering limits still apply after.

const DT: f64 = 0.01;
const V_ON: f64 = 32. / 3.6;
const V_FULL: f64 = 45. / 3.6;
const K_ON: f64 = 0.0006;
const K_FULL: f64 = 0.0018;
/// The catalogue offers 100..150; a stored value beyond it must not gain more.
const GAIN_MAX: f64 = 1.5;
/// m/s² of added lateral acceleration, and m/s² per second it may change.
pub const ACCEL_MAX: f64 = 0.5;
const RATE: f64 = 1.0;

pub struct Sample {
    /// `CurveCurvGain` / 100; 1 or less is off.
    pub gain: f64,
    /// m/s.
    pub speed: f64,
    /// The curvature after `turn_gain` (1/m, + right).
    pub curvature: f64,
    /// An ATC turn is running: the slow-turn gain owns this moment.
    pub turn: bool,
    /// The driver has the wheel, or a lane change runs or starts.
    pub handover: bool,
}

/// The added lateral acceleration (m/s², same sign as the request), or `None`
/// when nothing may be added this step.
fn target_accel(s: &Sample) -> Option<f64> {
    if !s.gain.is_finite() || !s.speed.is_finite() || !s.curvature.is_finite() {
        return None;
    }
    let gain = s.gain.min(GAIN_MAX);
    if gain <= 1. || s.turn || s.handover || s.speed <= V_ON || s.curvature.abs() <= K_ON {
        return None;
    }
    let by_speed = ((s.speed - V_ON) / (V_FULL - V_ON)).clamp(0., 1.);
    let by_curvature = ((s.curvature.abs() - K_ON) / (K_FULL - K_ON)).clamp(0., 1.);
    if by_speed <= 0. || by_curvature <= 0. {
        return None;
    }
    let accel = (gain - 1.) * s.curvature * by_speed * by_curvature * s.speed.powi(2);
    Some(accel.clamp(-ACCEL_MAX, ACCEL_MAX))
}

/// The curvature (1/m, same sign as the request) one step should add.
#[must_use]
pub fn target(s: &Sample) -> f64 {
    target_accel(s).map_or(0., |accel| accel / s.speed.powi(2))
}

/// The gain held between steps, as added lateral acceleration.
#[derive(Default)]
pub struct CurveGain {
    /// m/s², the state both limits apply to.
    pub added_accel: f64,
}

impl CurveGain {
    /// The added curvature for this step.
    pub fn update(&mut self, sample: &Sample) -> f64 {
        let Some(target) = target_accel(sample) else {
            self.added_accel = 0.;
            return 0.;
        };
        if self.added_accel * target < 0. {
            // The bend turned the other way; the old gain would steer against it.
            self.added_accel = 0.;
        }
        let step = RATE * DT;
        self.added_accel += (target - self.added_accel).clamp(-step, step);
        self.added_accel = self.added_accel.clamp(-ACCEL_MAX, ACCEL_MAX);
        if !self.added_accel.is_finite() {
            self.added_accel = 0.;
        }
        self.added_accel / sample.speed.powi(2)
    }

    /// The curvature to steer: the request plus this step's gain.
    pub fn apply(&mut self, sample: &Sample) -> f64 {
        let added = self.update(sample);
        if added == 0. {
            sample.curvature
        } else {
            sample.curvature + added
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{target, CurveGain, Sample, ACCEL_MAX};

    fn sample(gain: f64, speed: f64, curvature: f64) -> Sample {
        Sample {
            gain,
            speed,
            curvature,
            turn: false,
            handover: false,
        }
    }

    #[test]
    fn off_at_one_hundred_percent() {
        assert_eq!(target(&sample(1., 25., 0.002)), 0.);
        assert_eq!(target(&sample(0., 25., 0.002)), 0.);
        assert_eq!(target(&sample(f64::NAN, 25., 0.002)), 0., "no gain value");
    }

    #[test]
    fn scales_a_bend_in_both_directions() {
        let k = target(&sample(1.2, 25., 0.002));
        assert!((k - 0.0004).abs() < 1e-12, "{k}");
        let k = target(&sample(1.2, 25., -0.002));
        assert!((k + 0.0004).abs() < 1e-12, "{k}");
        // Above 45 km/h the full strength stays.
        assert!((target(&sample(1.2, 30., 0.002)) - 0.0004).abs() < 1e-12);
        // A stored value past the catalogue's 150 still gains at most 1.5,
        // and 25 m/s caps the added acceleration at 0.5 m/s².
        let capped = ACCEL_MAX / 625.;
        assert!((target(&sample(5., 25., 0.002)) - capped).abs() < 1e-12);
        assert_eq!(
            target(&sample(1.5, 25., 0.002)),
            target(&sample(2., 25., 0.002))
        );
    }

    #[test]
    fn untouched_slow_and_straight() {
        assert_eq!(target(&sample(1.5, 22. / 3.6, 0.002)), 0., "below 32 km/h");
        assert_eq!(target(&sample(1.5, 30. / 3.6, 0.002)), 0., "at 30 km/h");
        assert_eq!(target(&sample(1.5, 32. / 3.6, 0.002)), 0., "at 32 km/h");
        assert!(target(&sample(1.5, 33. / 3.6, 0.002)) > 0.);
        assert_eq!(target(&sample(1.5, 25., 0.0005)), 0., "a 2 km radius");
        assert_eq!(target(&sample(1.5, 25., 0.)), 0., "straight");
        assert_eq!(target(&sample(1.5, 0., 0.002)), 0., "standing");
        let mut s = sample(1.5, 25., 0.002);
        s.turn = true;
        assert_eq!(target(&s), 0., "an ATC turn");
        let mut s = sample(1.5, 25., 0.002);
        s.handover = true;
        assert_eq!(target(&s), 0., "the driver has the wheel");
    }

    #[test]
    fn fades_with_speed_and_curvature() {
        let mid_speed = target(&sample(1.2, (32. + 45.) / 2. / 3.6, 0.002));
        assert!((mid_speed - 0.5 * 0.2 * 0.002).abs() < 1e-9, "{mid_speed}");
        let mid_curvature = target(&sample(1.2, 25., (0.0006 + 0.0018) / 2.));
        assert!(
            (mid_curvature - 0.5 * 0.2 * 0.0012).abs() < 1e-9,
            "{mid_curvature}"
        );
    }

    #[test]
    fn hostile_inputs_add_nothing_and_do_not_panic() {
        let mut gain = CurveGain::default();
        assert_eq!(target(&sample(1.5, f64::NAN, 0.002)), 0.);
        assert_eq!(gain.update(&sample(1.5, f64::NAN, 0.002)), 0.);
        assert_eq!(target(&sample(1.5, 25., f64::NAN)), 0.);
        assert_eq!(target(&sample(1.5, f64::INFINITY, 0.002)), 0.);
        assert_eq!(gain.update(&sample(1.5, 25., f64::NAN)), 0.);
        assert!(gain.added_accel.is_finite());
    }

    #[test]
    fn an_unusable_speed_clears_a_held_gain() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.5, 25., 0.002));
        }
        for speed in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0., -1.] {
            let mut gain = CurveGain { added_accel: 0.25 };
            assert_eq!(target(&sample(1.5, speed, 0.002)), 0., "{speed}");
            assert_eq!(gain.update(&sample(1.5, speed, 0.002)), 0., "{speed}");
            assert_eq!(gain.added_accel, 0., "{speed}");
        }
    }

    #[test]
    fn switching_the_setting_off_or_leaving_the_bend_clears_it() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.5, 25., 0.002));
        }
        // Setting 100 while the bend is still asked for.
        assert_eq!(gain.update(&sample(1.0, 25., 0.002)), 0.);
        assert_eq!(gain.added_accel, 0.);
        for _ in 0..100 {
            gain.update(&sample(1.5, 25., 0.002));
        }
        // The bend straightens out.
        assert_eq!(gain.apply(&sample(1.5, 25., 0.0002)), 0.0002);
        assert_eq!(gain.added_accel, 0.);
    }

    #[test]
    fn each_frame_changes_the_boost_by_at_most_rate() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.2, 25., 0.002));
        }
        let mut last = gain.added_accel;
        // 120 -> 150 and 25 -> 26 m/s every frame: still 0.01 m/s² a frame.
        for frame in 0..50 {
            gain.update(&sample(1.5, 25. + f64::from(frame) * 0.02, 0.002));
            let change = (gain.added_accel - last).abs();
            assert!(change <= 1.0 * 0.01 + 1e-12, "{change}");
            last = gain.added_accel;
        }
        assert!((gain.added_accel - ACCEL_MAX).abs() < 1e-9);
    }

    #[test]
    fn bounded_and_fading_at_a_bounded_rate() {
        // 0.5 * 0.004 * 30² would be 1.8 m/s²; the cap holds it to 0.5.
        let k = target(&sample(1.5, 30., 0.004));
        assert!((k * 900. - ACCEL_MAX).abs() < 1e-9, "{k}");

        let mut gain = CurveGain::default();
        let first = gain.update(&sample(1.2, 25., 0.002));
        assert!(first > 0. && first < 0.0004, "ramps in: {first}");
        for _ in 0..100 {
            gain.update(&sample(1.2, 25., 0.002));
        }
        assert!((gain.added_accel - 0.25).abs() < 1e-9);
        let curved = gain.apply(&sample(1.2, 25., 0.002));
        assert!((curved - 0.0024).abs() < 1e-9, "{curved}");

        // 120 -> 110 inside the bend halves the target: 0.01 m/s² per frame.
        let held = gain.added_accel;
        gain.update(&sample(1.1, 25., 0.002));
        let after = gain.added_accel;
        let step = 1.0 * 0.01;
        assert!(after < held && held - after <= step + 1e-15, "{after}");
        assert!(after > 0., "not dropped in one frame");
    }

    #[test]
    fn the_driver_wheel_or_a_lane_change_drops_it_at_once() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.2, 25., 0.002));
        }
        let mut s = sample(1.2, 25., 0.002);
        s.handover = true;
        assert_eq!(gain.update(&s), 0.);
        assert_eq!(gain.added_accel, 0.);

        // An ATC turn drops it at once too.
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.2, 25., 0.002));
        }
        let mut s = sample(1.2, 25., 0.002);
        s.turn = true;
        assert_eq!(gain.update(&s), 0.);
        assert_eq!(gain.added_accel, 0.);
    }

    #[test]
    fn a_reversed_bend_does_not_steer_against_it() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.2, 25., 0.002));
        }
        assert!(gain.added_accel > 0.);
        // The bend turns left: the right-hand gain must go, not oppose.
        let stepped = gain.update(&sample(1.2, 25., -0.002));
        assert!(stepped <= 0., "no right-hand gain left: {stepped}");
        assert!(stepped > -0.0004, "and not overshooting left: {stepped}");
    }

    #[test]
    fn the_cap_holds_as_the_car_speeds_up() {
        let mut gain = CurveGain::default();
        for _ in 0..100 {
            gain.update(&sample(1.5, 25., 0.002));
        }
        assert!((gain.added_accel - ACCEL_MAX).abs() < 1e-12);
        // 25 -> 40 m/s with the same request: still 0.5 m/s², less curvature.
        let added = gain.update(&sample(1.5, 40., 0.002));
        assert!(added * 1600. <= ACCEL_MAX + 1e-12, "{added}");
        assert!((gain.added_accel - ACCEL_MAX).abs() < 1e-12);
    }
}
