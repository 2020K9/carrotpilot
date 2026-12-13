//! The two controller-quality metrics the shadow learner uses:
//!
//! - hunt: how much the P term and the error oscillate in the steering band
//!   (0.5-3 Hz). `H_score > 1` means hunting, `< 0.5` clean.
//! - under-track: in quasi-steady cornering, how much of the demand the loop
//!   leaves on the table. `U > 0.10` with a clean error means the gain is low.
//!
//! and the plateau regression that separates the `Kf` share of a steady-state
//! error (slope) from the `Ki` share (intercept).

use super::filter::{median, LowPass, MeanSquare, DT};
use std::collections::VecDeque;

/// Metrics are judged over 10 s windows.
pub const WINDOW: u32 = 1000;
/// A quasi-steady stretch needs `|ȧ_des| < 0.15` and lasts at least 4 s.
pub const PLATEAU_MIN: u32 = 400;
/// The first 2.5 s of a plateau still carry the transition.
pub const PLATEAU_SKIP: u32 = 250;
/// Points kept in the Ki regression (exponentially weighted).
pub const PLATEAU_POINTS: usize = 20;

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowReport {
    pub hunt: f64,
    pub reversals: u32,
    pub band_ratio: f64,
    pub under: f64,
    pub steady_samples: u32,
    pub frames: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub demand: f64,
    pub error: f64,
}

pub struct Metrics {
    lp_error: LowPass,
    lp_demand: LowPass,
    lp_demand_curve: LowPass,
    lp_error_lo: LowPass,
    lp_error_hi: LowPass,
    lp_p_lo: LowPass,
    lp_p_hi: LowPass,
    band_p_sign: f64,
    previous_demand: f64,
    have_previous_demand: bool,
    previous_error_slow: f64,
    have_previous_error: bool,
    frames: u32,
    band_error: MeanSquare,
    lp_error_rms: MeanSquare,
    reversals: u32,
    under: Vec<f64>,
    plateau_frames: u32,
    plateau_sum_demand: f64,
    plateau_sum_error: f64,
    plateau_samples: u32,
    plateaus: VecDeque<Point>,
    carry_sign: f64,
    carry_frames: u32,
    carry_sum: f64,
    carry: f64,
    pub last_report: WindowReport,
    pub windows: u32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            lp_error: LowPass::new(0.2),
            lp_demand: LowPass::new(0.2),
            lp_demand_curve: LowPass::new(0.08),
            lp_error_lo: LowPass::new(0.6),
            lp_error_hi: LowPass::new(2.5),
            lp_p_lo: LowPass::new(0.5),
            lp_p_hi: LowPass::new(3.0),
            band_p_sign: 0.,
            previous_demand: 0.,
            have_previous_demand: false,
            previous_error_slow: 0.,
            have_previous_error: false,
            frames: 0,
            band_error: MeanSquare::default(),
            lp_error_rms: MeanSquare::default(),
            reversals: 0,
            under: Vec::with_capacity(512),
            plateau_frames: 0,
            plateau_sum_demand: 0.,
            plateau_sum_error: 0.,
            plateau_samples: 0,
            plateaus: VecDeque::with_capacity(PLATEAU_POINTS),
            carry_sign: 0.,
            carry_frames: 0,
            carry_sum: 0.,
            carry: 0.,
            last_report: WindowReport::default(),
            windows: 0,
        }
    }
}

impl Metrics {
    pub fn reset(&mut self) {
        // The last closed window is a diagnosis (hunt score at the time of an
        // event), so it survives the reset; the accumulators do not.
        let last_report = self.last_report;
        let windows = self.windows;
        *self = Self {
            last_report,
            windows,
            ..Self::default()
        };
    }
    /// The slow (0.2 Hz) error the plateau regression looks at.
    pub fn slow_error(&self) -> f64 {
        self.lp_error.value
    }
    /// One gated frame: error `e` [m/s²], path demand `a_des` [m/s²], P term.
    pub fn push(&mut self, error: f64, demand: f64, p: f64) {
        if !(error.is_finite() && demand.is_finite() && p.is_finite()) {
            return;
        }
        self.frames += 1;
        let slow_error = self.lp_error.update(error);
        let slow_demand = self.lp_demand.update(demand);
        let curve = self.lp_demand_curve.update(demand);
        let error_lo = self.lp_error_lo.update(error);
        let error_hi = self.lp_error_hi.update(error);
        let p_lo = self.lp_p_lo.update(p);
        let p_hi = self.lp_p_hi.update(p);
        // A first-order band pass: LP(high) - LP(low).
        let band_error = error_lo - error_hi;
        let band_p = p_lo - p_hi;
        self.band_error.push(band_error);
        self.lp_error_rms.push(error_lo);

        // Count zero crossings of the band-passed P term with hysteresis: the
        // sign that matters is the last one seen above the amplitude threshold,
        // because at a crossing the signal itself is too small to test.
        if band_p.abs() > 0.04 {
            let sign = band_p.signum();
            if self.band_p_sign != 0. && sign != self.band_p_sign {
                self.reversals += 1;
            }
            self.band_p_sign = sign;
        }

        let demand_rate = if self.have_previous_demand {
            (slow_demand - self.previous_demand) / DT
        } else {
            0.
        };
        let error_rate = if self.have_previous_error {
            (slow_error - self.previous_error_slow) / DT
        } else {
            0.
        };
        self.previous_demand = slow_demand;
        self.previous_error_slow = slow_error;
        self.have_previous_demand = true;
        self.have_previous_error = true;
        // A plateau is flat in the demand *and* in the error: an error still
        // settling from the last corner would otherwise bias its intercept.
        let steady = demand_rate.abs() < 0.15 && error_rate.abs() < 0.15;

        // Under-track: only mid-window quasi-steady cornering with enough demand.
        if steady && self.frames > 250 && slow_demand.abs() >= 0.30 && self.under.len() < 512 {
            let direction = if slow_demand >= 0. { 1. } else { -1. };
            let shortfall = (direction * slow_error).max(0.);
            self.under.push(shortfall / slow_demand.abs());
        }

        // Plateau: quasi-steady stretch, first 2.5 s dropped, then the pair of
        // means becomes one regression point.
        if steady {
            self.plateau_frames += 1;
            if self.plateau_frames > PLATEAU_SKIP {
                self.plateau_sum_demand += slow_demand;
                self.plateau_sum_error += slow_error;
                self.plateau_samples += 1;
            }
        } else {
            if self.plateau_frames >= PLATEAU_MIN && self.plateau_samples > 100 {
                let point = Point {
                    demand: self.plateau_sum_demand / self.plateau_samples as f64,
                    error: self.plateau_sum_error / self.plateau_samples as f64,
                };
                if self.plateaus.len() == PLATEAU_POINTS {
                    self.plateaus.pop_front();
                }
                self.plateaus.push_back(point);
            }
            self.plateau_frames = 0;
            self.plateau_sum_demand = 0.;
            self.plateau_sum_error = 0.;
            self.plateau_samples = 0;
        }
        // Carry-over: the error left over when a curve ends (integral overshoot).
        if steady && self.plateau_frames == 1 {
            let direction = if curve >= 0. { 1. } else { -1. };
            self.carry_sign = if curve.abs() > 0.10 { -direction } else { 0. };
            self.carry_frames = 0;
            self.carry_sum = 0.;
        }
        if self.carry_sign != 0. && steady {
            self.carry_frames += 1;
            self.carry_sum += error;
            if self.carry_frames == 300 {
                self.carry = self.carry_sum / 300. * self.carry_sign;
            }
        } else if !steady {
            self.carry_sign = 0.;
        }
    }
    /// Close the 10 s window if it is full. `Some(report)` only then.
    pub fn window(&mut self) -> Option<WindowReport> {
        if self.frames < WINDOW {
            return None;
        }
        let band_ratio = self.band_error.rms() / (self.lp_error_rms.rms() + 0.03);
        let reversals = self.reversals;
        let hunt = (reversals as f64 / 8.).max(band_ratio / 0.6);
        let under = median(&mut self.under);
        let report = WindowReport {
            hunt,
            reversals,
            band_ratio,
            under,
            steady_samples: self.under.len() as u32,
            frames: self.frames,
        };
        self.frames = 0;
        self.band_error.reset();
        self.lp_error_rms.reset();
        self.reversals = 0;
        self.under.clear();
        self.windows = self.windows.saturating_add(1);
        self.last_report = report;
        Some(report)
    }
    pub fn carry_over(&self) -> f64 {
        self.carry
    }
    pub fn plateau_points(&self) -> usize {
        self.plateaus.len()
    }
    /// Exponentially weighted regression `e = beta * a_des + intercept` over
    /// the plateau points, newest weighted 1 and each older one 0.9 as much.
    pub fn regression(&self) -> Option<(f64, f64)> {
        let points = self.plateaus.len();
        if points < 4 {
            return None;
        }
        let mut weight_sum = 0.;
        let mut mean_x = 0.;
        let mut mean_y = 0.;
        for (index, point) in self.plateaus.iter().enumerate() {
            let age = (points - 1 - index) as i32;
            let weight = 0.9f64.powi(age);
            weight_sum += weight;
            mean_x += weight * point.demand;
            mean_y += weight * point.error;
        }
        if weight_sum <= 0. {
            return None;
        }
        mean_x /= weight_sum;
        mean_y /= weight_sum;
        let mut covariance = 0.;
        let mut variance = 0.;
        for (index, point) in self.plateaus.iter().enumerate() {
            let age = (points - 1 - index) as i32;
            let weight = 0.9f64.powi(age);
            covariance += weight * (point.demand - mean_x) * (point.error - mean_y);
            variance += weight * (point.demand - mean_x) * (point.demand - mean_x);
        }
        if variance < 1e-6 {
            return None;
        }
        let beta = covariance / variance;
        let intercept = mean_y - beta * mean_x;
        if beta.is_finite() && intercept.is_finite() {
            Some((beta, intercept))
        } else {
            None
        }
    }
    /// How many of the newest `window` plateaus carry a bias above `threshold`
    /// once the proportional share (`slope * demand`) is removed. That residual
    /// is the intercept the integrator is responsible for; the raw error also
    /// carries the slope the Kf side owns.
    pub fn bias_hits(&self, window: usize, threshold: f64, slope: f64) -> usize {
        self.plateaus
            .iter()
            .rev()
            .take(window)
            .filter(|point| (point.error - slope * point.demand).abs() > threshold)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(metrics: &mut Metrics, frames: usize, e: impl Fn(usize) -> f64, demand: f64, p: f64) {
        for i in 0..frames {
            let value = e(i);
            metrics.push(value, demand, p * value);
        }
    }

    #[test]
    fn a_clean_steady_loop_reports_no_hunting() {
        let mut metrics = Metrics::default();
        run(
            &mut metrics,
            WINDOW as usize,
            |i| 0.005 * (2. * std::f64::consts::PI * i as f64 * 0.01).sin(),
            1.0,
            0.8,
        );
        let report = metrics.window().expect("one window");
        assert!(report.hunt < 0.5, "hunt = {}", report.hunt);
        assert!(report.under.is_finite());
        assert!(report.under < 0.1);
    }

    #[test]
    fn a_1hz_p_term_is_hunting() {
        let mut metrics = Metrics::default();
        run(
            &mut metrics,
            WINDOW as usize,
            |i| 0.35 * (2. * std::f64::consts::PI * i as f64 * 0.01).sin(),
            1.0,
            1.0,
        );
        let report = metrics.window().expect("one window");
        assert!(report.hunt > 1.0, "hunt = {}", report.hunt);
        assert!(report.reversals > 8);
    }

    #[test]
    fn persistent_shortfall_shows_up_as_under_track() {
        let mut metrics = Metrics::default();
        // Steady demand 1.0 m/s^2 with a steady 0.3 m/s^2 error: U = 0.30.
        run(&mut metrics, 600, |_| 0.3, 1.0, 0.6);
        let report = metrics.window();
        // Window not full yet: no report, but the samples are collected.
        assert!(report.is_none());
        run(&mut metrics, 400, |_| 0.3, 1.0, 0.6);
        let report = metrics.window().expect("one window");
        assert!((report.under - 0.30).abs() < 0.02, "U = {}", report.under);
    }

    #[test]
    fn plateau_regression_separates_slope_from_intercept() {
        let mut metrics = Metrics::default();
        // Alternate steady plateaus with a long transient, so each pair of
        // (demand, error) means lands in the regression: e = 0.005*a_des + 0.06.
        for k in 0..8usize {
            let demand = if k.is_multiple_of(2) { 1.5 } else { 0.8 };
            for _ in 0..900 {
                metrics.push(0.005 * demand + 0.06, demand, 0.1);
            }
            for _ in 0..400 {
                metrics.push(0.0, demand + 2.0, 0.1);
            }
        }
        let (beta, intercept) = metrics.regression().expect("points");
        assert!((beta - 0.005).abs() < 0.02, "beta = {}", beta);
        assert!((intercept - 0.06).abs() < 0.02, "b = {}", intercept);
        assert!(metrics.bias_hits(12, 0.04, beta) >= 4);
        // A pure proportional error (slope only, no intercept) is not a bias.
        let mut slope_only = Metrics::default();
        for k in 0..8usize {
            let demand = if k.is_multiple_of(2) { 1.5 } else { 0.8 };
            for _ in 0..900 {
                slope_only.push(0.2 * demand, demand, 0.1);
            }
            for _ in 0..400 {
                slope_only.push(0.0, demand + 2.0, 0.1);
            }
        }
        let (beta, intercept) = slope_only.regression().expect("points");
        assert!(intercept.abs() < 0.02, "b = {intercept}");
        assert_eq!(slope_only.bias_hits(12, 0.04, beta), 0);
    }
}
