//! Driver-intervention episodes: when the grip is taken, why, and what the
//! learner would take from it (shadow only).
//!
//! The torque path never sets `driver_override`, so an intervention only stops
//! the integrator; the physics side is kept clean by torqued's own `pressed`
//! gate. Here the episode is classified into the three intents the user asked
//! for (gain short / authority limit / counter-steering) plus "could not
//! decide", and the shadow gains are nudged by the classified evidence only.

use super::ring::Ring;

/// Steering torque is a DBC count domain, not Nm: `steeringPressed` uses the
/// same 150 threshold. `λ` is this ratio, never a Nm conversion (spec §8.1).
pub const T_PRESS: f64 = 150.;
/// Episodes closer than this merge into one.
pub const MERGE: f64 = 0.3;
pub const MIN_DURATION: f64 = 0.4;
/// The window before the grip that states what was being asked.
pub const PRE: usize = 150;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The episode carried no usable evidence (indicator, big rate, low speed...).
    Excluded,
    /// The driver pulled towards the path: gain too low.
    Assist,
    /// The driver pulled towards the path but the output was at its authority.
    Saturated,
    /// The driver pulled against the path: too much torque, or hunting.
    Counter,
    /// Oscillation the driver suppressed.
    Hunt,
    /// No class reached its thresholds.
    Uncertain,
}

#[derive(Clone, Debug, Default)]
pub struct Episode {
    pub start: f64,
    pub end: f64,
    pub peak_lambda: f64,
    pub lambda_sum: f64,
    pub frames: u32,
    /// The 1.5 s before the grip (plus 0.5 s more for the indicator guard),
    /// copied when the grip starts: the episode can outlast the 3 s ring, and
    /// its cause is always in the seconds *before* it.
    pub pre: Vec<super::ring::Frame>,
    /// What the grip itself did: an indicator or a snatch during the grip is
    /// an intentional departure even when the window before it was clean.
    pub blinker: bool,
    pub rate_peak: f64,
}

impl Episode {
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Decision {
    pub class: Class,
    /// Evidence weight, 0.3..1.
    pub weight: f64,
    /// Share of the counter-steering correction per term (P, I, F).
    pub phi: [f64; 3],
    pub aim: f64,
    pub e_plus: f64,
    pub e_minus: f64,
    pub u_max: f64,
    pub sat_fraction: f64,
    pub correlation: f64,
}

impl Default for Decision {
    fn default() -> Self {
        Self {
            class: Class::Uncertain,
            weight: 0.,
            phi: [1. / 3.; 3],
            aim: 0.,
            e_plus: 0.,
            e_minus: 0.,
            u_max: 0.,
            sat_fraction: 0.,
            correlation: 0.,
        }
    }
}

pub struct Driver {
    pressed: bool,
    start: f64,
    end: f64,
    peak_lambda: f64,
    lambda_sum: f64,
    frames: u32,
    pre: Vec<super::ring::Frame>,
    blinker: bool,
    rate_peak: f64,
    /// Consensus of the torque sign with the measured acceleration change, so a
    /// harness whose column torque is inverted shows up instead of teaching.
    pub sign_agreement: f64,
}

impl Driver {
    /// The sign hypothesis is only distrusted after real negative evidence; a
    /// drive that never pulls keeps learning.
    pub fn sign_uncertain(&self) -> bool {
        self.sign_agreement < -0.3
    }
}

impl Default for Driver {
    fn default() -> Self {
        Self {
            pressed: false,
            start: 0.,
            end: 0.,
            peak_lambda: 0.,
            lambda_sum: 0.,
            frames: 0,
            pre: Vec::new(),
            blinker: false,
            rate_peak: 0.,
            sign_agreement: 0.,
        }
    }
}

impl Driver {
    /// One frame. Returns the episode when the grip has been released long
    /// enough to count it finished.
    pub fn frame(
        &mut self,
        t: f64,
        pressed: bool,
        lambda: f64,
        accel_rate: f64,
        ring: &Ring,
    ) -> Option<Episode> {
        if pressed {
            let restart = !self.pressed || t - self.end > MERGE;
            if restart {
                self.start = t;
                self.peak_lambda = 0.;
                self.lambda_sum = 0.;
                self.frames = 0;
                self.blinker = false;
                self.rate_peak = 0.;
                // Frames 1..=200: the grip's own frame is 0 and is not a cause.
                self.pre = (1..=PRE + 50).filter_map(|back| ring.get(back)).collect();
            }
            self.pressed = true;
            self.end = t;
            self.frames = self.frames.saturating_add(1);
            if let Some(current) = ring.get(0) {
                self.blinker |= current.blinker;
                let rate = f64::from(current.rate).abs();
                if rate.is_finite() && rate > self.rate_peak {
                    self.rate_peak = rate;
                }
            }
            if lambda.is_finite() {
                self.lambda_sum += lambda;
                if lambda.abs() > self.peak_lambda.abs() {
                    self.peak_lambda = lambda;
                }
                // Self-check of the torque sign: a pull should be followed by a
                // change in the measured acceleration. A harness whose column
                // torque is inverted shows up here instead of teaching.
                if accel_rate.is_finite() && accel_rate.abs() > 0.05 && lambda.abs() > 0.2 {
                    let agree = lambda.signum() * accel_rate.signum();
                    self.sign_agreement =
                        (0.999 * self.sign_agreement + 0.001 * agree).clamp(-1., 1.);
                }
            }
            return None;
        }
        if self.pressed && t - self.end > MERGE {
            self.pressed = false;
            return Some(self.take());
        }
        None
    }
    fn take(&mut self) -> Episode {
        Episode {
            start: self.start,
            end: self.end,
            peak_lambda: self.peak_lambda,
            lambda_sum: self.lambda_sum,
            frames: self.frames,
            pre: std::mem::take(&mut self.pre),
            blinker: std::mem::take(&mut self.blinker),
            rate_peak: std::mem::take(&mut self.rate_peak),
        }
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Classify a finished episode from the window captured before it started.
pub fn classify(episode: &Episode, hunt: f64) -> Decision {
    let mut decision = Decision::default();
    let duration = episode.duration();
    // 1.5 s before the grip (spec DRIVER_W_PRE) for the statistics, and the
    // extra 0.5 s kept beside it for the indicator / steer-rate exclusion.
    // A frame with a missing signal would poison every mean it enters, so the
    // window keeps only real measurements.
    let pre: Vec<super::ring::Frame> = episode
        .pre
        .iter()
        .take(PRE)
        .copied()
        .filter(super::ring::Frame::is_finite)
        .collect();
    let guard: Vec<super::ring::Frame> = episode.pre.clone();
    if pre.len() < 20 {
        decision.class = Class::Uncertain;
        return decision;
    }
    let n = pre.len() as f64;
    let mean_demand = pre.iter().map(|f| f64::from(f.a_des)).sum::<f64>() / n;
    let mean_speed = pre.iter().map(|f| f64::from(f.speed)).sum::<f64>() / n;
    // The driver's own pull decides the direction. The window before the grip
    // holds the EPS assist torque (the driver is not holding the wheel yet),
    // so its mean says nothing about which way the driver pulled.
    let grip_lambda = episode.lambda_sum / f64::from(episode.frames.max(1));
    let direction = if mean_demand >= 0. { 1. } else { -1. };
    decision.e_plus = pre
        .iter()
        .map(|f| (direction * f64::from(f.error)).max(0.))
        .fold(0., f64::max);
    decision.e_minus = pre
        .iter()
        .map(|f| (-direction * f64::from(f.error)).max(0.))
        .fold(0., f64::max);
    decision.u_max = pre
        .iter()
        .map(|f| f64::from(f.u_req).abs())
        .fold(0., f64::max);
    decision.sat_fraction = pre.iter().filter(|f| f.saturated).count() as f64 / n;
    decision.aim = direction * grip_lambda;
    decision.correlation = correlation(&pre);

    let rate_peak = guard
        .iter()
        .map(|f| f64::from(f.rate).abs())
        .filter(|rate| rate.is_finite())
        .fold(episode.rate_peak, f64::max);
    let blinker = episode.blinker || guard.iter().any(|f| f.blinker);
    let lambda_peak = episode.peak_lambda.abs();
    let excluded = blinker
        || rate_peak > 150.
        || lambda_peak > 6.
        || (mean_demand.abs() < 0.25 && hunt < 1.0)
        || (duration > 8. && lambda_peak < 2.)
        || mean_speed < 8.33
        || episode.frames < (MIN_DURATION * 100.) as u32;

    decision.weight = (lambda_peak / 2.).clamp(0.3, 1.) * (duration / 1.5).clamp(0.4, 1.);
    if excluded {
        decision.class = Class::Excluded;
        return decision;
    }
    let toward = decision.aim >= 0.4 && decision.e_plus >= 0.25;
    let authority = decision.sat_fraction >= 0.25 || decision.u_max >= 0.85;
    if toward && authority {
        decision.class = Class::Saturated;
    } else if toward && decision.u_max < 0.80 {
        decision.class = Class::Assist;
    } else if decision.aim <= -0.4 && decision.e_minus >= 0.20 {
        decision.class = Class::Counter;
        decision.phi = contribution(&pre);
    } else if hunt >= 1.0 && decision.correlation < -0.3 {
        decision.class = Class::Hunt;
    } else {
        decision.class = Class::Uncertain;
    }
    decision
}

/// Share of the pre-window's P/I/F magnitude, floored at 0.1 each.
fn contribution(pre: &[super::ring::Frame]) -> [f64; 3] {
    let sum = |f: fn(&super::ring::Frame) -> f32| {
        pre.iter()
            .map(|frame| f64::from(f(frame)).abs())
            .sum::<f64>()
    };
    let parts = [sum(|f| f.p), sum(|f| f.i), sum(|f| f.f)];
    let total: f64 = parts.iter().map(|p| p.max(0.1)).sum();
    if total <= 0. {
        return [1. / 3.; 3];
    }
    [
        parts[0].max(0.1) / total,
        parts[1].max(0.1) / total,
        parts[2].max(0.1) / total,
    ]
}

/// Pearson correlation between the column torque and the high-passed measured
/// lateral acceleration over the pre-window.
fn correlation(pre: &[super::ring::Frame]) -> f64 {
    let n = pre.len() as f64;
    if n < 10. {
        return 0.;
    }
    let mean_yaw = pre.iter().map(|f| f64::from(f.a_yaw)).sum::<f64>() / n;
    let mut x = Vec::with_capacity(pre.len());
    let mut y = Vec::with_capacity(pre.len());
    for frame in pre {
        x.push(f64::from(frame.t_col));
        y.push(f64::from(frame.a_yaw) - mean_yaw);
    }
    let mean_x = x.iter().sum::<f64>() / n;
    let mean_y = y.iter().sum::<f64>() / n;
    let mut cov = 0.;
    let mut var_x = 0.;
    let mut var_y = 0.;
    for i in 0..x.len() {
        cov += (x[i] - mean_x) * (y[i] - mean_y);
        var_x += (x[i] - mean_x) * (x[i] - mean_x);
        var_y += (y[i] - mean_y) * (y[i] - mean_y);
    }
    if var_x <= 0. || var_y <= 0. {
        return 0.;
    }
    (cov / (var_x.sqrt() * var_y.sqrt())).clamp(-1., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pif::ring::{Frame, Ring};

    #[test]
    fn episodes_need_a_release_gap_to_finish() {
        let mut driver = Driver::default();
        let ring = Ring::default();
        assert!(driver.frame(1.0, true, 1.0, 0.1, &ring).is_none());
        assert!(driver.frame(1.1, true, 1.0, 0.1, &ring).is_none());
        assert!(driver.frame(1.2, false, 0., 0., &ring).is_none());
        let episode = driver.frame(1.6, false, 0., 0., &ring).expect("finished");
        assert!((episode.duration() - 0.1).abs() < 1e-9);
        assert!(episode.frames >= 2);
    }

    fn fill(ring: &mut Ring, frames: usize, f: impl Fn(usize) -> Frame) {
        for i in 0..frames {
            ring.push(f(i));
        }
    }

    fn pre_of(ring: &Ring) -> Vec<Frame> {
        (1..=PRE + 50).filter_map(|back| ring.get(back)).collect()
    }

    fn episode_with(pre: Vec<Frame>, lambda_sum: f64, frames: u32) -> Episode {
        Episode {
            start: 3.0,
            end: 3.5,
            peak_lambda: lambda_sum / f64::from(frames.max(1)),
            lambda_sum,
            frames,
            pre,
            blinker: false,
            rate_peak: 0.,
        }
    }

    #[test]
    fn a_pull_towards_the_path_with_headroom_is_a_gain_short_episode() {
        let mut ring = Ring::default();
        // 4 s of a left demand with a 0.4 m/s^2 shortfall and no saturation.
        // The assist torque before the grip is +100 counts and the driver's own
        // pull is +225 counts: both towards the curve.
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: 100.,
            rate: 20.,
            ..Frame::default()
        });
        let episode = episode_with(pre_of(&ring), 1.5 * 50., 50);
        let decision = classify(&episode, 0.2);
        assert_eq!(decision.class, Class::Assist);
        assert!(decision.weight > 0.3);
    }

    #[test]
    fn the_grip_decides_the_direction_not_the_assist_before_it() {
        // Same clean window before the grip, but the driver pulled against the
        // curve: that is counter-steering, not a gain shortfall.
        let mut ring = Ring::default();
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: -0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: -100.,
            rate: 20.,
            ..Frame::default()
        });
        let decision = classify(&episode_with(pre_of(&ring), -1.5 * 50., 50), 0.2);
        assert_eq!(decision.class, Class::Counter);
    }

    #[test]
    fn a_turn_signal_during_the_grip_excludes_the_episode() {
        let mut ring = Ring::default();
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: 0.,
            rate: 20.,
            ..Frame::default()
        });
        let mut episode = episode_with(pre_of(&ring), 1.5 * 50., 50);
        episode.blinker = true;
        assert_eq!(classify(&episode, 0.2).class, Class::Excluded);
    }

    #[test]
    fn an_episode_longer_than_the_ring_is_still_classified() {
        // 5 s grip: its start is long gone from the 3 s ring, but the pre-window
        // was copied when the grip began, so the cause is still there.
        let mut ring = Ring::default();
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: 100.,
            rate: 20.,
            ..Frame::default()
        });
        let mut driver = Driver::default();
        let ring_at_grip = ring.clone();
        ring.push(Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: 140.,
            rate: 20.,
            ..Frame::default()
        });
        assert!(driver.frame(4.0, true, 0.9, 0.2, &ring).is_none());
        driver.pre = (1..=PRE + 50)
            .filter_map(|back| ring_at_grip.get(back))
            .collect();
        let episode = episode_with(std::mem::take(&mut driver.pre), 1.4 * 500., 500);
        assert_eq!(classify(&episode, 0.2).class, Class::Assist);
    }

    #[test]
    fn the_same_pull_at_the_output_limit_is_authority_not_gain() {
        let mut ring = Ring::default();
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.97,
            saturated: true,
            speed: 15.,
            t_col: 100.,
            rate: 20.,
            ..Frame::default()
        });
        let decision = classify(&episode_with(pre_of(&ring), 1.5 * 50., 50), 0.2);
        assert_eq!(decision.class, Class::Saturated);
    }

    #[test]
    fn a_missing_signal_in_the_window_does_not_poison_the_means() {
        let mut ring = Ring::default();
        fill(&mut ring, 400, |_| Frame {
            a_des: 1.5,
            error: 0.4,
            u_req: 0.4,
            speed: 15.,
            t_col: 100.,
            rate: 20.,
            ..Frame::default()
        });
        let mut pre = pre_of(&ring);
        pre[10].error = f32::NAN;
        let decision = classify(&episode_with(pre, 1.5 * 50., 50), 0.2);
        assert_eq!(decision.class, Class::Assist);
    }
}
