//! Closed-loop tool-variable estimate of the controller-frame gain `Ĝ`, one
//! per speed band, and the `Kf` it implies.
//!
//! The plant gain `Kf` is only ever observed multiplied with whatever the car
//! and the card do, and an ordinary least squares fit of `u -> a` is biased by
//! the feedback in `u`. The design therefore regresses the *exogenous* path
//! demand `z` on the measured acceleration `ã` and on the delayed torque `ũ`:
//!
//! ```text
//! Ĝ_b = Cov_w(z, ã) / Cov_w(z, ũ)      Kf_tgt = (factor / Ĝ_b) ^ c_f
//! ```
//!
//! With no evidence `c_f = 0`, so `Kf_tgt = 1`: the learner falls back to the
//! physical authority instead of chasing noise.
//!
//! Statistics are committed 3 s late (1 s blocks in a FIFO), so a steering
//! error event can drop the 3 s before it retroactively (spec §9.3).

use super::filter::{Delay, LowPass, DT};

/// Below this the path demand has no leverage (`§7.1`: 10 km/h, R=30 m).
pub const Z_MIN: f64 = 0.30;
pub const VAR_Z_MIN: f64 = 0.05;
/// Seconds of valid evidence before an estimate is used at all.
pub const N_EFF_MIN: f64 = 60.;
/// Evidence time constant of `c_f = 1 - exp(-n_eff / CONF_TAU)`.
pub const CONF_TAU: f64 = 240.;
/// Frames per commit block (1 s).
pub const BLOCK: u32 = 100;
/// Blocks held back before committing (3 s).
pub const HOLD_BLOCKS: usize = 3;

/// Why `estimate()` refused the current statistics: one bit per failed check,
/// in the order `estimate()` evaluates them. `0` means the estimate is valid.
/// The log carries this per band so a drive with `n_eff = 0` can be read as
/// "not enough evidence yet" instead of "the learner never saw a sample".
pub mod reject {
    /// Fewer than two committed rows: nothing to regress at all.
    pub const ROWS: u16 = 1 << 0;
    /// Committed evidence below `N_EFF_MIN`.
    pub const SHORT: u16 = 1 << 1;
    /// `Var(z)` below `VAR_Z_MIN`: the demand did not move enough.
    pub const VAR: u16 = 1 << 2;
    /// `|Cov(z,u)|` below 1e-3: the torque did not follow the demand.
    pub const COV: u16 = 1 << 3;
    /// `|Ĝ|` outside 0.05..20.
    pub const GAIN: u16 = 1 << 4;
    /// A statistic was not finite.
    pub const NONFINITE: u16 = 1 << 5;
}

/// What a band's IV holds, whether or not it can be used yet. The logged
/// `n_eff` only moves when a whole estimate is valid, so without this an
/// audit cannot tell "no evidence" from "evidence short of 60 s", "no
/// demand", "statistics rejected" or "a sign flip wiped it".
#[derive(Clone, Copy, Debug, Default)]
pub struct Diagnostics {
    /// Committed evidence (s): what `n_eff` would be if it were published.
    pub committed_s: f64,
    /// Closed 1 s blocks still waiting for the 3-block hold.
    pub pending_blocks: u32,
    /// Gated frames whose filtered `|z|` stayed below `Z_MIN`.
    pub demand_rejected: u32,
    /// Gated frames dropped because a value was not finite.
    pub nonfinite_rejected: u32,
    pub var_z: f64,
    pub cov_zu: f64,
    pub gain: f64,
    pub reject: u16,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    n: f64,
    z: f64,
    a: f64,
    u: f64,
    zz: f64,
    za: f64,
    zu: f64,
}

impl Sums {
    fn add(&mut self, z: f64, a: f64, u: f64) {
        self.n += 1.;
        self.z += z;
        self.a += a;
        self.u += u;
        self.zz += z * z;
        self.za += z * a;
        self.zu += z * u;
    }
    fn merge(&mut self, other: &Sums) {
        self.n += other.n;
        self.z += other.z;
        self.a += other.a;
        self.u += other.u;
        self.zz += other.zz;
        self.za += other.za;
        self.zu += other.zu;
    }
    fn covariance(&self) -> Option<(f64, f64, f64)> {
        if self.n < 2. {
            return None;
        }
        let n = self.n;
        let mean_z = self.z / n;
        let mean_a = self.a / n;
        let mean_u = self.u / n;
        let var_z = self.zz / n - mean_z * mean_z;
        let cov_za = self.za / n - mean_z * mean_a;
        let cov_zu = self.zu / n - mean_z * mean_u;
        Some((var_z, cov_za, cov_zu))
    }
}

/// What one band's evidence says. `g` is signed: a negative value means the
/// yaw-rate sign hypothesis is wrong (or the torque sign is), and the caller
/// must not turn it into a gain.
#[derive(Clone, Copy, Debug)]
pub struct Estimate {
    pub g: f64,
    pub n_eff: f64,
    pub var_z: f64,
    pub confidence: f64,
}

#[derive(Clone)]
pub struct Iv {
    committed: Sums,
    block: Sums,
    block_frames: u32,
    pending: std::collections::VecDeque<Sums>,
    lp_z: LowPass,
    lp_a: LowPass,
    lp_u: LowPass,
    delay: Delay,
    /// Gated frames whose filtered demand had no leverage (`|z| < Z_MIN`).
    demand_rejected: u32,
    /// Gated frames dropped for a non-finite value.
    nonfinite_rejected: u32,
}

impl Default for Iv {
    fn default() -> Self {
        Self {
            committed: Sums::default(),
            block: Sums::default(),
            block_frames: 0,
            pending: std::collections::VecDeque::with_capacity(HOLD_BLOCKS + 2),
            lp_z: LowPass::new(0.3),
            lp_a: LowPass::new(0.3),
            lp_u: LowPass::new(0.3),
            delay: Delay::new(0),
            demand_rejected: 0,
            nonfinite_rejected: 0,
        }
    }
}

impl Iv {
    /// Feed every frame's raw torque so the delay line keeps its timing even
    /// while the gate is closed.
    pub fn delayed(&mut self, u: f64) -> f64 {
        let delayed = self.delay.push(u);
        self.lp_u.update(delayed)
    }
    /// The live delay changed enough to rebuild the line (the sample offset
    /// would otherwise lag the estimate by the whole change).
    pub fn set_delay_frames(&mut self, frames: usize) {
        if self.delay.frames != frames {
            self.delay = Delay::new(frames);
            self.lp_u.reset();
        }
    }
    /// One gated sample. `u_delayed` is `delayed(u)` from the same frame.
    pub fn push(&mut self, z: f64, a: f64, u_delayed: f64) {
        let z = self.lp_z.update(z);
        let a = self.lp_a.update(a);
        if !(z.is_finite() && a.is_finite() && u_delayed.is_finite()) {
            self.nonfinite_rejected = self.nonfinite_rejected.saturating_add(1);
            return;
        }
        self.block_frames += 1;
        if z.abs() >= Z_MIN {
            self.block.add(z, a, u_delayed);
        } else {
            self.demand_rejected = self.demand_rejected.saturating_add(1);
        }
        if self.block_frames >= BLOCK {
            self.close_block();
        }
    }
    fn close_block(&mut self) {
        if self.block.n > 0. {
            self.pending.push_back(self.block);
            while self.pending.len() > HOLD_BLOCKS {
                if let Some(oldest) = self.pending.pop_front() {
                    self.committed.merge(&oldest);
                }
            }
        }
        self.block = Sums::default();
        self.block_frames = 0;
    }
    /// A trigger just happened: the last 3 s must not teach the learner.
    /// Returns how many 1 s blocks were discarded.
    pub fn drop_recent(&mut self) -> u32 {
        let dropped = self.pending.len() as u32 + u32::from(self.block.n > 0.);
        self.pending.clear();
        self.block = Sums::default();
        self.block_frames = 0;
        // The filtered torque ran through the discarded time (a grip moves it a
        // long way), so it restarts from a clean sample instead of carrying
        // that excursion into the next window.
        self.lp_u.reset();
        dropped
    }
    pub fn reset(&mut self) {
        *self = Self {
            delay: Delay::new(self.delay.frames),
            ..Self::default()
        };
    }
    pub fn seconds(&self) -> f64 {
        self.committed.n / (1. / DT)
    }
    /// Why the band cannot produce an estimate right now, and what it has
    /// collected so far. `estimate()` keeps its own logic; this only reports
    /// the same checks as bits so the drive log can explain `n_eff = 0`.
    pub fn diagnostics(&self) -> Diagnostics {
        let committed_s = self.seconds();
        let mut reject = 0u16;
        let mut out = Diagnostics {
            committed_s,
            pending_blocks: self.pending.len() as u32,
            demand_rejected: self.demand_rejected,
            nonfinite_rejected: self.nonfinite_rejected,
            var_z: f64::NAN,
            cov_zu: f64::NAN,
            gain: f64::NAN,
            reject: 0,
        };
        if committed_s < N_EFF_MIN {
            reject |= reject::SHORT;
        }
        let Some((var_z, cov_za, cov_zu)) = self.committed.covariance() else {
            out.reject = reject | reject::ROWS;
            return out;
        };
        out.var_z = var_z;
        out.cov_zu = cov_zu;
        if !(var_z.is_finite() && cov_za.is_finite() && cov_zu.is_finite()) {
            out.reject = reject | reject::NONFINITE;
            return out;
        }
        if var_z < VAR_Z_MIN {
            reject |= reject::VAR;
        }
        if cov_zu.abs() < 1e-3 {
            reject |= reject::COV;
        } else {
            let g = cov_za / cov_zu;
            out.gain = g;
            if !g.is_finite() {
                reject |= reject::NONFINITE;
            } else if g.abs() > 20. || g.abs() < 0.05 {
                reject |= reject::GAIN;
            }
        }
        out.reject = reject;
        out
    }
    pub fn estimate(&self) -> Option<Estimate> {
        let (var_z, cov_za, cov_zu) = self.committed.covariance()?;
        let n_eff = self.seconds();
        if n_eff < N_EFF_MIN || var_z < VAR_Z_MIN || cov_zu.abs() < 1e-3 {
            return None;
        }
        let g = cov_za / cov_zu;
        if !g.is_finite() || g.abs() > 20. || g.abs() < 0.05 {
            return None;
        }
        let confidence = 1. - (-n_eff / CONF_TAU).exp();
        Some(Estimate {
            g,
            n_eff,
            var_z,
            confidence,
        })
    }
}

/// One band's `Kf` state: the value the learner would apply, its evidence and
/// the factor it is referenced to.
#[derive(Clone, Copy, Debug)]
pub struct KfBand {
    pub kf: f64,
    pub factor_ref: f64,
    pub g: f64,
    pub n_eff: f64,
    pub confidence: f64,
    pub target: f64,
    pub at_bound: bool,
    pub conflict: bool,
}

/// The Kf range follows the whole Carrot Web setting range of LateralTorqueKf
/// (0..200 x 0.01 = 0..2.0). Until 2026-12-24 it was the narrower 0.50..1.30.
pub const KF_MIN: f64 = 0.0;
pub const KF_MAX: f64 = 2.0;
/// Log-space slew per second, from the spec's +0.03 / -0.05 per minute.
const KF_UP_PER_S: f64 = 0.03 / 60.;
const KF_DOWN_PER_S: f64 = 0.05 / 60.;

impl KfBand {
    pub fn new(kf: f64, factor: f64) -> Self {
        Self {
            kf: kf.clamp(KF_MIN, KF_MAX),
            factor_ref: factor,
            g: f64::NAN,
            n_eff: 0.,
            confidence: 0.,
            target: kf.clamp(KF_MIN, KF_MAX),
            at_bound: false,
            conflict: false,
        }
    }
    /// One 1 s decision tick. `factor` is the latAccelFactor the controller ran.
    pub fn update(&mut self, estimate: Option<Estimate>, factor: f64, dt: f64) {
        if !factor.is_finite() || factor <= 0. {
            return;
        }
        // The physical authority moved (live estimate stepped): re-reference
        // the multiplier so Kf keeps meaning "residual on top of factor".
        if self.factor_ref > 0. && (factor / self.factor_ref - 1.).abs() > 5e-3 {
            let shift = (factor / self.factor_ref).powf(self.confidence);
            self.kf = (self.kf * shift).clamp(KF_MIN, KF_MAX);
            self.factor_ref = factor;
        }
        let Some(estimate) = estimate else {
            self.at_bound = self.bound();
            return;
        };
        self.g = estimate.g;
        self.n_eff = estimate.n_eff;
        self.confidence = estimate.confidence;
        if estimate.g <= 0. {
            // Sign conflict: the yaw hypothesis and the torque do not agree,
            // so there is nothing to convert. Keep the current value.
            self.conflict = true;
            self.at_bound = self.bound();
            return;
        }
        self.conflict = false;
        let target = (factor / estimate.g)
            .powf(estimate.confidence)
            .clamp(KF_MIN, KF_MAX);
        self.target = target;
        let (from, to) = (self.kf.ln(), target.ln());
        let step = (1. / 30.) * (to - from);
        let step = step.clamp(-KF_DOWN_PER_S * dt, KF_UP_PER_S * dt);
        self.kf = (from + step).exp().clamp(KF_MIN, KF_MAX);
        self.at_bound = self.bound();
    }
    /// Drop the evidence, keep the value: a yaw-sign or mode change means the
    /// estimate was made in another convention, and until 60 s of new evidence
    /// arrive there is none.
    pub fn reset_estimate(&mut self) {
        self.g = f64::NAN;
        self.n_eff = 0.;
        self.confidence = 0.;
        self.target = self.kf;
        self.conflict = false;
        self.at_bound = self.bound();
    }
    fn bound(&self) -> bool {
        self.kf <= KF_MIN + 1e-3 || self.kf >= KF_MAX - 1e-3
    }
}

/// `Kf` interpolated over the band centres (flat outside), the way the spec
/// applies a single scalar to the PID each frame.
pub fn kf_at(speed: f64, kf_l: f64, kf_m: f64, kf_h: f64) -> f64 {
    const CENTRES: [f64; 3] = [4.8, 11.2, 22.];
    if !speed.is_finite() {
        return kf_h;
    }
    if speed <= CENTRES[0] {
        return kf_l;
    }
    if speed >= CENTRES[2] {
        return kf_h;
    }
    if speed <= CENTRES[1] {
        let t = (speed - CENTRES[0]) / (CENTRES[1] - CENTRES[0]);
        return kf_l + t * (kf_m - kf_l);
    }
    let t = (speed - CENTRES[1]) / (CENTRES[2] - CENTRES[1]);
    kf_m + t * (kf_h - kf_m)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `frames` samples of a clean linear plant `a = g*u + noise`, with an
    /// exogenous demand `z` (a 0.1 Hz path demand) that drives `u` and does not
    /// depend on `a`.
    fn feed(iv: &mut Iv, g: f64, frames: usize, noise: f64) {
        let mut seed = 12345u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 33) as f64 / (1u64 << 31) as f64) - 0.5
        };
        for i in 0..frames {
            let t = i as f64 * DT;
            let z = 0.9 * (2. * std::f64::consts::PI * 0.1 * t).sin();
            let u = z / g * 0.8;
            let a = g * u + noise * random();
            let delayed = iv.delayed(u);
            iv.push(z, a, delayed);
        }
    }

    #[test]
    fn iv_recovers_the_plant_gain_after_the_evidence_minimum() {
        let mut iv = Iv::default();
        feed(&mut iv, 2.6, 10_000, 0.02);
        let estimate = iv.estimate().expect("evidence above 60 s");
        assert!((estimate.g - 2.6).abs() < 0.15, "g = {}", estimate.g);
    }

    #[test]
    fn no_estimate_before_enough_evidence() {
        let mut iv = Iv::default();
        feed(&mut iv, 2.6, 2_000, 0.02);
        assert!(iv.estimate().is_none());
        assert!(iv.seconds() < N_EFF_MIN);
    }

    #[test]
    fn a_trigger_drops_the_three_seconds_before_it() {
        let mut iv = Iv::default();
        feed(&mut iv, 2.6, 10_000, 0.02);
        let before = iv.seconds();
        let dropped = iv.drop_recent();
        assert!(iv.seconds() <= before);
        assert!((1..=3).contains(&dropped), "dropped = {dropped}");
    }

    #[test]
    fn kf_target_is_one_until_there_is_evidence() {
        let mut band = KfBand::new(1., 2.3);
        band.update(None, 2.3, 1.);
        assert!((band.kf - 1.).abs() < 1e-9);
        // With full confidence and a plant that matches factor, Kf walks to 1.
        band.update(
            Some(Estimate {
                g: 2.3,
                n_eff: 4_000.,
                var_z: 1.,
                confidence: 1.,
            }),
            2.3,
            1.,
        );
        assert!((band.kf - 1.).abs() < 1e-6);
    }

    #[test]
    fn a_stronger_plant_pulls_kf_down_slowly_and_clamps_it() {
        let mut band = KfBand::new(1., 2.6);
        for _ in 0..10_000 {
            band.update(
                Some(Estimate {
                    g: 1.0e6, // a plant far stronger than assumed: Kf wants 0
                    n_eff: 4_000.,
                    var_z: 1.,
                    confidence: 1.,
                }),
                2.6,
                1.,
            );
        }
        assert!(band.kf <= KF_MIN + 1e-3);
        assert!(band.at_bound);
    }

    #[test]
    fn kf_can_climb_to_the_web_range_maximum() {
        let mut band = KfBand::new(1., 2.0);
        for _ in 0..100_000 {
            band.update(
                Some(Estimate {
                    g: 1.0, // factor / g = 2.0, the web maximum
                    n_eff: 4_000.,
                    var_z: 1.,
                    confidence: 1.,
                }),
                2.0,
                1.,
            );
        }
        assert!((band.kf - KF_MAX).abs() < 1e-3, "kf = {}", band.kf);
    }

    #[test]
    fn a_negative_gain_never_becomes_a_multiplier() {
        let mut band = KfBand::new(1., 2.6);
        band.update(
            Some(Estimate {
                g: -2.6,
                n_eff: 4_000.,
                var_z: 1.,
                confidence: 1.,
            }),
            2.6,
            1.,
        );
        assert!(band.kf > 0.99 && band.kf < 1.01);
        assert!(band.conflict);
    }

    #[test]
    fn kf_interpolates_between_band_centres() {
        assert_eq!(kf_at(3., 0.8, 1.0, 1.2), 0.8);
        assert_eq!(kf_at(22., 0.8, 1.0, 1.2), 1.2);
        assert!((kf_at(11.2, 0.8, 1.0, 1.2) - 1.0).abs() < 1e-9);
        assert!(kf_at(8., 0.8, 1.0, 1.2) > 0.8 && kf_at(8., 0.8, 1.0, 1.2) < 1.0);
    }

    #[test]
    fn diagnostics_before_the_minimum_say_the_evidence_is_short() {
        let mut iv = Iv::default();
        feed(&mut iv, 2.6, 2_000, 0.02);
        assert!(iv.estimate().is_none());
        let report = iv.diagnostics();
        assert_ne!(
            report.reject & reject::SHORT,
            0,
            "reject = {}",
            report.reject
        );
        assert!(report.committed_s > 0. && report.committed_s < N_EFF_MIN);
        assert!(report.pending_blocks <= HOLD_BLOCKS as u32);
    }

    #[test]
    fn diagnostics_count_the_frames_without_demand() {
        let mut iv = Iv::default();
        for _ in 0..10 {
            let delayed = iv.delayed(0.1);
            iv.push(0.01, 0.02, delayed);
        }
        let report = iv.diagnostics();
        assert_eq!(report.demand_rejected, 10);
        assert_eq!(report.pending_blocks, 0);
        assert_ne!(report.reject & reject::ROWS, 0);
    }

    #[test]
    fn diagnostics_count_the_frames_dropped_for_a_bad_value() {
        let mut iv = Iv::default();
        iv.push(1., 0.2, f64::NAN);
        assert_eq!(iv.diagnostics().nonfinite_rejected, 1);
    }

    #[test]
    fn reset_clears_the_diagnostics_with_the_evidence() {
        let mut iv = Iv::default();
        feed(&mut iv, 2.6, 500, 0.02);
        assert!(iv.diagnostics().committed_s > 0.);
        iv.reset();
        let report = iv.diagnostics();
        assert_eq!(report.committed_s, 0.);
        assert_eq!(report.demand_rejected, 0);
        assert_eq!(report.nonfinite_rejected, 0);
        assert_eq!(report.pending_blocks, 0);
    }
}
