//! K9 P/I/F/D online-learning design (`handoff-tmp/k9-pif-adaptive-
//! learning-spec.md`), shadow learner plus the opt-in apply switch.
//!
//! What it does: every frame it watches the lateral loop and computes what the
//! P/I/F/D gains *would* be asked to be, why, and with what evidence, and writes
//! that into `ControlsState.lateralLearn`. On a steering fault, CAN drop or
//! sustained saturation it keeps a 1 s / 3 s snapshot of the frames before the
//! event in `ControlsState.lateralEvent`.
//!
//! Mode 1 (default) is shadow only: it has no write path to `Pid`, `Torque` or
//! anything the card sees. `Sample` is plain data copied out of the controller,
//! the learner owns every value it changes, and `Command` only carries the log
//! snapshots, so a drive's torque is identical to the same code without this
//! module. Only when the Carrot Web switch `LateralPifApply` is on (mode 2) and
//! `LateralTorqueCustom == 0` does `lateral.rs` slew `pid.gains.p/i/f/d`
//! towards the learner's values, once there is enough driving evidence and on
//! gated frames only.
//!
//! It also cannot fail the frame: no unwrap, no panicking indexing, every input
//! is finite-checked before use, and `update` returns an error only for a
//! params read, the same class of error the controller already returns.

pub mod driver;
pub mod estimate;
pub mod filter;
pub mod log;
pub mod metrics;
pub mod ring;

use crate::parameters::Parameters;
use estimate::{kf_at, Iv, KfBand, KF_MAX, KF_MIN};
use filter::{LowPass, DT};
use log::{EventLog, LearnLog};
use metrics::Metrics;
use ring::{Ring, RING};

/// `LateralPifMode`: 0 off, 1 shadow. 2/3 are reserved by the design and are
/// clamped to shadow here, so a stray value can never do more than log.
/// `LateralPifApply` (web switch, default off) promotes a shadow run to
/// MODE_APPLY, which the log reports as mode 2 (limited apply).
pub const MODE_OFF: i32 = 0;
pub const MODE_SHADOW: i32 = 1;
pub const MODE_APPLY: i32 = 2;
pub const MODE_MAX: i32 = MODE_SHADOW;

/// `torqued`'s learning floor (10 km/h) and the bottom of band L.
pub const V_MIN: f64 = 10. / 3.6;
/// Kp/Ki are judged at 30 km/h and above (`step.freeze` keeps its own 18 km/h).
pub const EVAL_MIN_SPEED: f64 = 8.33;
/// Band edges: L [V_MIN, 8.33), M [8.33, 15), H [15, inf).
pub const BAND_L_MAX: f64 = 8.33;
pub const BAND_M_MAX: f64 = 15.;
/// Sanity ceiling: no K9 lateral learning above 144 km/h.
pub const V_MAX: f64 = 40.;

// The learning clamps cover the whole Carrot Web range of the matching
// LateralTorque* setting (carrot_settings.json: KpV/KiV/Kf 0..200, Kd
// 0..10000, all x 0.01): the user asked for learning over as wide a range as
// the web settings allow. (2026-12-24: was Kp 0.80..1.50, Ki 0.10..0.40,
// Kf 0.50..1.30 and no Kd.)
pub const KP_MIN: f64 = 0.0;
pub const KP_MAX: f64 = 2.0;
pub const KP_STEP_UP: f64 = 0.01;
/// Fraction of `Kp_crit` the stability diagnostic logs (the learner no longer
/// clamps `Kp` to it: the user asked for the full web range).
pub const KP_CEIL_COEF: f64 = 0.75;
/// EPS first-order lag assumed until a step-steer log measures it (spec ⚠️).
pub const KP_TAU_S: f64 = 0.25;
pub const KI_MIN: f64 = 0.0;
pub const KI_MAX: f64 = 2.0;
pub const KD_MIN: f64 = 0.0;
pub const KD_MAX: f64 = 100.0;
/// Kd learning steps (absolute gain, the web unit is x 0.01).
pub const KD_STEP_UP: f64 = 0.01;
pub const KD_STEP_DOWN: f64 = 0.005;
/// Kd budgets per 10 minutes: additive, not log-space (Kd starts at 0).
pub const KD_UP_BUDGET: f64 = 0.10;
pub const KD_DOWN_BUDGET: f64 = 0.10;
/// Evidence minimums before `LateralPifApply` may touch the controller gains:
/// ten 10 s evaluation windows (100 s of evaluated driving) and that long of
/// clean gated samples, plus at least one valid 60 s IV estimate for Kf.
pub const APPLY_MIN_WINDOWS: u32 = 10;
pub const APPLY_MIN_CLEAN_S: f64 = 100.;
/// The sign hypothesis flips to -1 below this agreement with the angle-model
/// acceleration (spec ⚠️ #6), and only comes back to +1 above [`YAW_BACK`].
pub const YAW_FLIP: f64 = -0.2;
/// Hysteresis: with one threshold at -0.2 a hypothesis whose agreement hovers
/// at the edge flips back and forth, and every flip throws away the IV
/// evidence, the Kf estimates, the metrics and the driver episodes collected so
/// far. d7 averaged -0.21, a thousandth of a point from that edge, so the drive
/// could have lost its evidence every few seconds without ever being wrong.
pub const YAW_BACK: f64 = 0.1;
/// Driver-episode gain budget: log increments per 10 minutes.
pub const UP_BUDGET: f64 = 0.05;
pub const DOWN_BUDGET: f64 = 0.08;
/// A trigger freezes learning at least this long (then 30/60/180 by stress).
pub const FREEZE_S: f64 = 5.;
/// How many triggered windows can be held for the log at once (a second
/// trigger 50 ms after the first must not erase the first one).
const STICKY_QUEUE: usize = 8;
/// Gates that mean "this frame does not teach": the whole learner state is
/// held (init, estimates, gains, episodes). Speed/rate/saturation/active are
/// sample-level gates and do not stop the 1 Hz decisions.
const PAUSE_BITS: u16 = hold::ACTIVE
    | hold::CUSTOM
    | hold::FAULT
    | hold::SENSORS
    | hold::MODEL
    | hold::NNFF
    | hold::FROZEN
    | hold::VALUE
    | hold::YAW;

/// `LateralLearn.holdReason` bits: every gate that held the learner off this
/// frame, so an audit can tell "no data" from "quiet road".
pub mod hold {
    pub const ACTIVE: u16 = 1 << 0;
    pub const CUSTOM: u16 = 1 << 1;
    pub const SPEED: u16 = 1 << 2;
    pub const FAULT: u16 = 1 << 3;
    pub const SENSORS: u16 = 1 << 4;
    pub const MODEL: u16 = 1 << 5;
    pub const PRESSED: u16 = 1 << 6;
    pub const SATURATED: u16 = 1 << 7;
    pub const NNFF: u16 = 1 << 8;
    pub const RATE: u16 = 1 << 9;
    pub const FROZEN: u16 = 1 << 10;
    pub const VALUE: u16 = 1 << 11;
    pub const YAW: u16 = 1 << 12;
}

/// `LateralEvent.triggerMask` bits.
pub mod trigger {
    pub const FAULT_TEMPORARY: u32 = 1 << 0;
    pub const FAULT_PERMANENT: u32 = 1 << 1;
    pub const CAN_INVALID: u32 = 1 << 2;
    pub const CAN_TIMEOUT: u32 = 1 << 3;
    pub const SATURATED: u32 = 1 << 4;
    pub const SENSORS_INVALID: u32 = 1 << 5;
    pub const INVALID_LKAS: u32 = 1 << 6;
    pub const LOW_SPEED_ALERT: u32 = 1 << 7;
}

/// Every trigger bit, in the order `trigger_at` debounce slots are indexed.
const TRIGGERS: [u32; 8] = [
    trigger::FAULT_TEMPORARY,
    trigger::FAULT_PERMANENT,
    trigger::CAN_INVALID,
    trigger::CAN_TIMEOUT,
    trigger::SATURATED,
    trigger::SENSORS_INVALID,
    trigger::INVALID_LKAS,
    trigger::LOW_SPEED_ALERT,
];

/// One frame, copied out of the controller. Nothing here is retained by
/// reference: the learner cannot reach back into the controller.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub speed: f64,
    pub yaw_rate: f64,
    pub steer_angle: f64,
    pub steer_rate: f64,
    pub steer_torque: f64,
    pub steer_torque_eps: f64,
    pub blinker: bool,
    pub pressed: bool,
    pub active: bool,
    pub custom: i32,
    pub model_checks: bool,
    pub fault_temporary: bool,
    pub fault_permanent: bool,
    pub can_valid: bool,
    pub can_timeout: bool,
    pub sensors_invalid: bool,
    pub invalid_lkas: bool,
    pub low_speed_alert: bool,
    pub saturated: bool,
    pub limited: bool,
    pub curvature_limited: bool,
    pub safety_limited: bool,
    pub factor: f64,
    pub friction: f64,
    pub gain_p: f64,
    pub gain_i: f64,
    pub gain_f: f64,
    pub gain_d: f64,
    pub delay: f64,
    pub nnff: bool,
    pub error: f64,
    pub p: f64,
    pub i: f64,
    pub f: f64,
    pub u_req: f64,
    pub u_can: f64,
    pub can_raw: f64,
    pub curvature: f64,
    pub curvature_actual: f64,
    pub actual_accel: f64,
    pub steer_ratio: f64,
    pub lateral_flags: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PifLog {
    pub learn: Option<LearnLog>,
    pub event: Option<EventLog>,
}

/// Band index for a speed: 0 = L, 1 = M, 2 = H.
pub fn band(speed: f64) -> usize {
    if speed < BAND_L_MAX {
        0
    } else if speed < BAND_M_MAX {
        1
    } else {
        2
    }
}

/// `Kp_crit = sqrt(1 + (w*tau)^2) / G` with `w*d + atan(w*tau) = PI`.
/// `None` when the inputs cannot define a limit.
pub fn kp_critical(delay: f64, tau: f64, gain: f64) -> Option<f64> {
    if !(delay.is_finite() && tau.is_finite() && gain.is_finite()) || delay <= 0. || gain <= 0. {
        return None;
    }
    let phi = |w: f64| w * delay + (w * tau).atan() - std::f64::consts::PI;
    let (mut low, mut high) = (1e-6, std::f64::consts::PI / delay);
    if phi(high) < 0. {
        return None;
    }
    for _ in 0..60 {
        let middle = 0.5 * (low + high);
        if phi(middle) > 0. {
            high = middle;
        } else {
            low = middle;
        }
    }
    let w = 0.5 * (low + high);
    Some((1. + (w * tau).powi(2)).sqrt() / gain)
}

/// Log-space gain change, clamped to the user's range.
fn bump(gain: f64, amount: f64, low: f64, high: f64) -> f64 {
    if !amount.is_finite() {
        return gain;
    }
    (gain * amount.exp()).clamp(low, high.max(low))
}

pub struct Pif {
    /// A value that differs between controlsd runs: the audit needs it to tell
    /// two runs' counters apart instead of guessing from a time gap.
    run_id: u32,
    frame: u64,
    mode_read: i32,
    mode: i32,
    epoch: u32,
    ring: Ring,
    iv: [Iv; 3],
    kf: [KfBand; 3],
    kp: f64,
    ki: f64,
    kd: f64,
    kp_target: f64,
    ki_target: f64,
    kd_target: f64,
    metrics: Metrics,
    driver: driver::Driver,
    hold: u16,
    paused: bool,
    kp_cap: f64,
    yaw_sign: f64,
    trigger_mask: u32,
    a_des_lp: LowPass,
    a_des_rate: LowPass,
    previous_a_des: f64,
    previous_a_yaw: f64,
    have_previous: bool,
    pressed_until: f64,
    pressed_before: f64,
    was_pressed: bool,
    was_custom: bool,
    freeze_until: f64,
    saturation_held: f64,
    saturation_reported: bool,
    trigger_at: [f64; 8],
    event_id: u32,
    sticky: std::collections::VecDeque<EventLog>,
    sticky_until: f64,
    yaw_agree: f64,
    /// How many times the sign hypothesis has flipped in this run (logged: a
    /// flapping hypothesis and a settled one cannot be told apart by
    /// `yawAgree` alone).
    yaw_switches: u32,
    kp_no_up_until: f64,
    kp_up_streak: u32,
    ki_up_until: f64,
    ki_down_until: f64,
    up_credit: f64,
    down_credit: f64,
    kd_up_credit: f64,
    kd_down_credit: f64,
    credit_epoch: f64,
    /// Gated (hold == 0) seconds collected this run: the apply evidence clock.
    clean_s: f64,
    last_speed: f64,
    band_frames: [u32; 3],
    band_saturated: [u32; 3],
    bias: f64,
    kf_conflict: bool,
    i_high: bool,
    authority_short: bool,
    class_a: u32,
    class_b: u32,
    class_c: u32,
    episodes: u32,
    uncertain: u32,
    dropped: u32,
    events_dropped: u32,
    initialized: bool,
}

impl Default for Pif {
    fn default() -> Self {
        Self {
            run_id: 0,
            frame: 0,
            mode_read: -1,
            mode: MODE_SHADOW,
            epoch: 0,
            ring: Ring::default(),
            iv: [Iv::default(), Iv::default(), Iv::default()],
            kf: [
                KfBand::new(1., 0.),
                KfBand::new(1., 0.),
                KfBand::new(1., 0.),
            ],
            kp: 1.,
            ki: 0.1,
            kd: 0.,
            kp_target: 1.,
            ki_target: 0.1,
            kd_target: 0.,
            metrics: Metrics::default(),
            driver: driver::Driver::default(),
            hold: 0,
            paused: false,
            kp_cap: f64::NAN,
            yaw_sign: 1.,
            trigger_mask: 0,
            a_des_lp: LowPass::new(1.),
            a_des_rate: LowPass::new(1.),
            previous_a_des: 0.,
            previous_a_yaw: 0.,
            have_previous: false,
            pressed_until: -1e9,
            pressed_before: -1e9,
            was_pressed: false,
            was_custom: false,
            freeze_until: -1e9,
            saturation_held: 0.,
            saturation_reported: false,
            trigger_at: [-1e9; 8],
            event_id: 0,
            sticky: std::collections::VecDeque::with_capacity(STICKY_QUEUE),
            sticky_until: -1e9,
            yaw_agree: 0.,
            yaw_switches: 0,
            kp_no_up_until: -1e9,
            kp_up_streak: 0,
            ki_up_until: -1e9,
            ki_down_until: -1e9,
            up_credit: 0.,
            down_credit: 0.,
            kd_up_credit: 0.,
            kd_down_credit: 0.,
            credit_epoch: 0.,
            clean_s: 0.,
            last_speed: 0.,
            band_frames: [0; 3],
            band_saturated: [0; 3],
            bias: f64::NAN,
            kf_conflict: false,
            i_high: false,
            authority_short: false,
            class_a: 0,
            class_b: 0,
            class_c: 0,
            episodes: 0,
            uncertain: 0,
            dropped: 0,
            events_dropped: 0,
            initialized: false,
        }
    }
}

impl Pif {
    /// A learner for one controlsd run. `run_id` must differ between runs
    /// (controller passes the process start time); 0 means "unknown", which the
    /// audit reads as an old log.
    pub fn new(run_id: u32) -> Self {
        Self {
            run_id,
            ..Self::default()
        }
    }
    /// `SteeringLearnReset`: drop every learned gain and the evidence behind it
    /// (a fresh learner in this process, same run id). The controller slews to
    /// its vehicle defaults separately (`Lateral::reset_pif`) and the next
    /// update re-reads the mode.
    pub fn reset_learning(&mut self) {
        *self = Self::new(self.run_id);
    }
    /// The shadow gains start from what the controller is actually running, so
    /// a drive is not spent walking back from a default.
    fn seed(&mut self, sample: &Sample) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        if sample.gain_p.is_finite() && sample.gain_p > 0. {
            self.kp = sample.gain_p.clamp(KP_MIN, KP_MAX);
        }
        if sample.gain_i.is_finite() && sample.gain_i > 0. {
            self.ki = sample.gain_i.clamp(KI_MIN, KI_MAX);
        }
        if sample.gain_d.is_finite() && sample.gain_d >= 0. {
            self.kd = sample.gain_d.clamp(KD_MIN, KD_MAX);
        }
        let kf = if sample.gain_f.is_finite() && sample.gain_f > 0. {
            sample.gain_f.clamp(KF_MIN, KF_MAX)
        } else {
            1.
        };
        for entry in &mut self.kf {
            *entry = KfBand::new(kf, sample.factor);
        }
        self.ki = self.ki.clamp(KI_MIN, KI_MAX);
        self.kp_target = self.kp;
        self.ki_target = self.ki;
        self.kd_target = self.kd;
        self.kp_cap = kp_critical(sample.delay, KP_TAU_S, self.kf_gain(2))
            .map(|value| (KP_CEIL_COEF * value).min(KP_MAX))
            .unwrap_or(KP_MAX);
    }
    fn rearm(&mut self) {
        // A mode change restarts the evidence: a sample that straddles it
        // belongs to neither configuration.
        for iv in &mut self.iv {
            iv.reset();
        }
        self.metrics.reset();
        self.driver.reset();
        for band in &mut self.kf {
            band.reset_estimate();
        }
        self.kp_up_streak = 0;
        self.saturation_held = 0.;
        self.trigger_mask = 0;
        self.clean_s = 0.;
    }
    /// Whether the web switch is on and the controller is in apply mode. While
    /// this is true and [`Self::apply_target`] is `None` the controller holds
    /// the gains it already has; when it turns false the controller slews back
    /// to the vehicle defaults (see `lateral.rs`).
    pub fn apply_enabled(&self) -> bool {
        self.mode == MODE_APPLY
    }
    /// The gains the controller may run with, or `None` when there is not
    /// enough driving evidence yet (10 evaluation windows, 100 s of clean
    /// gated samples, at least one valid 60 s IV estimate for Kf) or this frame
    /// is gated (manual steering, standstill, low speed, saturation, fault...).
    pub fn apply_target(&self) -> Option<[f64; 4]> {
        if self.mode != MODE_APPLY || self.paused || self.hold != 0 {
            return None;
        }
        let windows_ok =
            self.metrics.windows >= APPLY_MIN_WINDOWS && self.clean_s >= APPLY_MIN_CLEAN_S;
        let kf_ok = self.iv.iter().any(|iv| iv.estimate().is_some());
        if !(windows_ok && kf_ok) {
            return None;
        }
        let kf = kf_at(self.last_speed, self.kf[0].kf, self.kf[1].kf, self.kf[2].kf);
        Some([self.kp, self.ki, kf, self.kd])
    }
    /// Every frame. `params` is read only for `LateralPifMode` and the web
    /// switch `LateralPifApply`, on the same ten-frame cadence `lateral.rs`
    /// uses for its keys. A read that fails (an unregistered key, a corrupt
    /// value) leaves the learner in shadow mode: the shadow learner must never
    /// be able to fail a control frame.
    pub fn update(&mut self, sample: &Sample, params: &mut impl Parameters) -> PifLog {
        self.frame = self.frame.wrapping_add(1);
        let t = self.frame as f64 * DT;
        // The ten-minute budget rolls with the clock, before anything can
        // spend it (an episode runs before the 1 Hz judgement).
        if (t / 600.).floor() != self.credit_epoch {
            self.credit_epoch = (t / 600.).floor();
            self.up_credit = 0.;
            self.down_credit = 0.;
            self.kd_up_credit = 0.;
            self.kd_down_credit = 0.;
        }
        if self.mode_read < 0 || self.frame.is_multiple_of(10) {
            let mode = params
                .integer_or("LateralPifMode", MODE_SHADOW)
                .unwrap_or(MODE_SHADOW)
                .clamp(0, MODE_MAX);
            let apply = params.boolean_or("LateralPifApply", false).unwrap_or(false);
            let logged = if mode == MODE_OFF {
                MODE_OFF
            } else if apply {
                MODE_APPLY
            } else {
                MODE_SHADOW
            };
            if logged != self.mode_read {
                if self.mode_read >= 0 {
                    self.epoch = self.epoch.wrapping_add(1);
                    self.rearm();
                }
                self.mode_read = logged;
            }
        }
        self.mode = self.mode_read.max(0);
        self.last_speed = sample.speed;

        let speed = sample.speed;
        let a_yaw_raw = speed * sample.yaw_rate;
        let a_des = sample.curvature * speed * speed;
        let a_vm = sample.actual_accel;

        // Sign hypothesis: v*yawRate must have the same sign as the angle-model
        // acceleration (spec ⚠️ #6). A wrong hypothesis shows up here and the
        // learner flips it; the raw agreement is logged either way.
        if a_yaw_raw.is_finite()
            && a_vm.is_finite()
            && speed > V_MIN
            && a_yaw_raw.abs() > 0.20
            && a_vm.abs() > 0.20
        {
            let agree = if a_yaw_raw.signum() == a_vm.signum() {
                1.
            } else {
                -1.
            };
            self.yaw_agree = (0.9995 * self.yaw_agree + 0.0005 * agree).clamp(-1., 1.);
        }
        let yaw_sign = if self.yaw_agree < YAW_FLIP {
            -1.
        } else if self.yaw_agree > YAW_BACK {
            1.
        } else {
            // Inside the band the hypothesis that is already running holds:
            // re-deciding on every frame in here is what loses the evidence.
            self.yaw_sign
        };
        if yaw_sign != self.yaw_sign {
            self.yaw_switches = self.yaw_switches.saturating_add(1);
            // The angle convention just changed: every statistic collected in
            // the old one (committed or still pending) is in the wrong sign.
            self.yaw_sign = yaw_sign;
            self.epoch = self.epoch.wrapping_add(1);
            for iv in &mut self.iv {
                iv.reset();
            }
            for band in &mut self.kf {
                band.reset_estimate();
            }
            self.metrics.reset();
            // An episode in progress, or an acceleration difference taken
            // across the flip, would mix the two torque signs into one piece of
            // evidence.
            self.driver.reset();
            // The ring still holds frames written in the old sign, and the next
            // grip would copy them as its cause window.
            self.ring.reset();
            self.have_previous = false;
            self.kp_cap = f64::NAN;
        }
        let a_yaw = yaw_sign * a_yaw_raw;

        let demand_rate = if self.have_previous {
            self.a_des_rate.update((a_des - self.previous_a_des) / DT)
        } else {
            0.
        };
        let accel_rate = if self.have_previous {
            (a_yaw - self.previous_a_yaw) / DT
        } else {
            0.
        };
        self.previous_a_des = a_des;
        self.previous_a_yaw = a_yaw;
        self.have_previous = true;
        let slow_demand = self.a_des_lp.update(a_des);

        if sample.pressed {
            self.pressed_until = t + 1.5;
            self.pressed_before = t;
            self.was_pressed = true;
        }

        // ---- gate (spec §2 G0) ----
        let mut hold = 0u16;
        if !sample.active {
            hold |= hold::ACTIVE;
        }
        if sample.custom > 0 {
            hold |= hold::CUSTOM;
        }
        if !(V_MIN..=V_MAX).contains(&speed) {
            hold |= hold::SPEED;
        }
        if sample.fault_temporary
            || sample.fault_permanent
            || !sample.can_valid
            || sample.can_timeout
        {
            hold |= hold::FAULT;
        }
        if sample.sensors_invalid || sample.invalid_lkas || sample.low_speed_alert {
            hold |= hold::SENSORS;
        }
        if !sample.model_checks {
            hold |= hold::MODEL;
        }
        if sample.nnff {
            hold |= hold::NNFF;
        }
        if sample.saturated || sample.limited || sample.curvature_limited || sample.safety_limited {
            hold |= hold::SATURATED;
        }
        if sample.steer_rate.abs() > 150. || demand_rate.abs() > 1.5 {
            hold |= hold::RATE;
        }
        if t < self.freeze_until {
            hold |= hold::FROZEN;
        }
        if sample.pressed || t - self.pressed_until < 0. {
            hold |= hold::PRESSED;
        }
        if self.driver.sign_uncertain() {
            hold |= hold::YAW;
        }
        if !(speed.is_finite()
            && a_yaw.is_finite()
            && a_des.is_finite()
            && sample.error.is_finite()
            && sample.u_req.is_finite()
            && sample.factor.is_finite())
        {
            hold |= hold::VALUE;
        }
        if self.was_pressed && !sample.pressed && t - self.pressed_before > 1.5 {
            // A grip just ended: the 3 s before it are not evidence, and the
            // 10 s metric window that contains it must not decide either.
            self.was_pressed = false;
            for iv in &mut self.iv {
                self.dropped = self.dropped.saturating_add(iv.drop_recent());
            }
            self.metrics.reset();
        }
        // Switching to the manual table must not let the last seconds of the
        // learned configuration teach the shadow (spec §10.2: ON drops FIFO).
        if self.was_custom != (sample.custom > 0) {
            self.was_custom = sample.custom > 0;
            for iv in &mut self.iv {
                self.dropped = self.dropped.saturating_add(iv.drop_recent());
            }
            self.metrics.reset();
        }
        self.hold = hold;
        self.paused = hold & PAUSE_BITS != 0;
        // Seeding waits for a frame that may teach: a drive that starts on the
        // manual table must not take that table's gains as its baseline.
        if !self.paused {
            self.seed(sample);
        }

        // ---- ring + events (recorded in every mode) ----
        self.ring.push(ring::Frame {
            u_req: sample.u_req as f32,
            u_can: sample.u_can as f32,
            can_raw: sample.can_raw as f32,
            angle: sample.steer_angle as f32,
            rate: sample.steer_rate as f32,
            a_yaw: a_yaw as f32,
            a_vm: a_vm as f32,
            curvature: sample.curvature as f32,
            a_des: a_des as f32,
            t_col: sample.steer_torque as f32,
            t_eps: sample.steer_torque_eps as f32,
            speed: speed as f32,
            error: sample.error as f32,
            p: sample.p as f32,
            i: sample.i as f32,
            f: sample.f as f32,
            flags: sample.lateral_flags,
            pressed: sample.pressed,
            blinker: sample.blinker,
            active: sample.active,
            saturated: sample.saturated,
        });
        let triggers = self.rising(sample);
        if triggers != 0 {
            self.event(t, triggers);
        }
        if sample.saturated {
            self.saturation_held += DT;
            if self.saturation_held >= 1.5 && !self.saturation_reported {
                self.saturation_reported = true;
                self.event(t, trigger::SATURATED);
            }
        } else {
            self.saturation_held = 0.;
            self.saturation_reported = false;
        }
        // An event raised on this frame freezes from this frame on, not from
        // the next one: the gate is re-read after `event()` moved the freeze,
        // and the log says so too (holdReason carries the bit that held it).
        if t < self.freeze_until {
            self.paused = true;
            self.hold |= hold::FROZEN;
        }
        let event = self.sticky_event(t);

        if self.mode == MODE_OFF {
            return PifLog { learn: None, event };
        }

        // The PID works in its own torque sign (`lateral_torque.rs` publishes
        // `log.output = -output`), and the acceleration it compares against is
        // in that same sign. The IV must regress the torque that produced the
        // measured acceleration, so it takes the controller sign, not the car
        // command's: without this the gain comes out negative and Kf never
        // learns. `sample.u_req` itself stays the car command for the log.
        let u_internal = -sample.u_req;
        // Delay lines run every frame; only the gate decides what is a sample.
        let mut delayed = [0.; 3];
        for (index, iv) in self.iv.iter_mut().enumerate() {
            delayed[index] = iv.delayed(u_internal);
        }
        // Quantise the delay to 5 frames (50 ms): rebuilding a delay line per
        // frame would allocate in the control loop for a value that jitters.
        let delay_frames = (((sample.delay.max(0.) / DT) / 5.).round() as usize) * 5;
        for iv in &mut self.iv {
            iv.set_delay_frames(delay_frames);
        }
        let index = band(speed);
        // Saturation is measured over active lateral frames, outside the gate:
        // `saturated` holds the gate closed, so counting inside it would always
        // report 0 %.
        if sample.active {
            self.band_frames[index] = self.band_frames[index].saturating_add(1);
            if sample.saturated {
                self.band_saturated[index] = self.band_saturated[index].saturating_add(1);
            }
        }
        if self.hold == 0 {
            self.clean_s += DT;
            self.iv[index].push(a_des, a_yaw, delayed[index]);
            if speed >= EVAL_MIN_SPEED {
                self.metrics.push(sample.error, slow_demand, sample.p);
            }
        }
        let lambda = yaw_sign * sample.steer_torque / driver::T_PRESS;
        if let Some(episode) = self
            .driver
            .frame(t, sample.pressed, lambda, accel_rate, &self.ring)
        {
            self.episode(t, speed, &episode);
        }

        // ---- 1 Hz decisions ----
        if self.frame.is_multiple_of(100) {
            self.tick(t, sample, speed);
        }
        // The targets are what the learner would ask for right now, so they
        // follow every path that moved a gain (tick, episode), not just tick.
        self.kp_target = self.kp;
        self.ki_target = self.ki;
        self.kd_target = self.kd;
        PifLog {
            learn: Some(self.snapshot(sample, index, a_yaw, a_des, yaw_sign)),
            event,
        }
    }

    fn rising(&mut self, sample: &Sample) -> u32 {
        let now = current_mask(sample);
        let rising = now & !self.trigger_mask;
        self.trigger_mask = now;
        rising
    }
    fn event(&mut self, t: f64, triggers: u32) {
        let mut triggers = triggers;
        for (index, bit) in TRIGGERS.iter().enumerate() {
            if triggers & bit != 0 && t - self.trigger_at[index] < 2. {
                triggers &= !bit;
            }
        }
        if triggers == 0 {
            return;
        }
        for (index, bit) in TRIGGERS.iter().enumerate() {
            if triggers & bit != 0 {
                self.trigger_at[index] = t;
            }
        }
        let peaks = ring::capture(&self.ring, RING);
        // Only a signal that was really measured may set the stress: the
        // extreme's default 0 is "missing", not "quiet".
        let mut usable = 0;
        let mut stress = 0.0_f64;
        for (extreme, scale) in [
            (&peaks.u_req, 0.90),
            (&peaks.rate, 200.),
            (&peaks.a_yaw, 3.0),
        ] {
            if extreme.seen {
                let value = f64::from(extreme.abs) / scale;
                if value.is_finite() {
                    usable += 1;
                    stress = stress.max(value);
                }
            }
        }
        // No usable signal at all is not a quiet event: hold learning for the
        // longest period we have instead of the shortest.
        let stress = if usable == 0 { 1.0 } else { stress };
        // Retroactive exclusion: the 3 s before the event do not teach, and the
        // next 30/60/180 s (by stress) do not either.
        for iv in &mut self.iv {
            self.dropped = self.dropped.saturating_add(iv.drop_recent());
        }
        self.metrics.reset();
        self.saturation_held = 0.;
        let freeze: f64 = if stress >= 1.0 {
            180.
        } else if stress >= 0.6 {
            60.
        } else {
            30.
        };
        // A weak event after a severe one must not shorten the freeze the
        // severe one asked for.
        self.freeze_until = self.freeze_until.max(t + freeze.max(FREEZE_S));
        // This frame is already held, and the snapshot below must say so.
        self.paused = true;
        self.hold |= hold::FROZEN;
        self.event_id = self.event_id.wrapping_add(1);
        // A signal that was never a real measurement is NaN in the log, not 0:
        // "missing" and "measured zero" are different diagnoses.
        let abs = |extreme: &ring::Extreme| {
            if extreme.seen {
                extreme.abs
            } else {
                f32::NAN
            }
        };
        let signed = |extreme: &ring::Extreme, high: bool| {
            if extreme.seen {
                if high {
                    extreme.max
                } else {
                    extreme.min
                }
            } else {
                f32::NAN
            }
        };
        let at = |extreme: &ring::Extreme| {
            if extreme.seen {
                extreme.t_abs
            } else {
                f32::NAN
            }
        };
        let event = EventLog {
            id: self.event_id,
            triggers,
            window_ms: (peaks.frames as f64 * DT * 1000.).round() as u32,
            u_req: abs(&peaks.u_req),
            u_can: abs(&peaks.u_can),
            can_rate: abs(&peaks.can_rate),
            angle: abs(&peaks.angle),
            rate: abs(&peaks.rate),
            accel: abs(&peaks.a_vm),
            curvature: abs(&peaks.curvature),
            driver_torque: abs(&peaks.t_col),
            speed: signed(&peaks.speed, true),
            t_before: at(&peaks.rate),
            stress: stress as f32,
            a_yaw_max: signed(&peaks.a_yaw, true),
            a_yaw_min: signed(&peaks.a_yaw, false),
            error_max: signed(&peaks.error, true),
            error_min: signed(&peaks.error, false),
            u_req_max: signed(&peaks.u_req, true),
            u_req_min: signed(&peaks.u_req, false),
            t_u_req: at(&peaks.u_req),
            t_u_can: at(&peaks.u_can),
            t_rate: at(&peaks.rate),
            t_accel: at(&peaks.a_vm),
            t_driver: at(&peaks.t_col),
            t_error: at(&peaks.error),
            t_a_yaw: at(&peaks.a_yaw),
            hold: self.hold,
            sat_fraction: peaks.sat_fraction,
        };
        // Events are published one after another, each for its own five
        // seconds: a second trigger 50 ms later waits its turn instead of
        // shortening the first one's window or being erased by it.
        // Space is made only by what has already expired, so an event that
        // lands exactly when an older one finishes still gets its turn.
        if !self.sticky.is_empty() && t >= self.sticky_until {
            self.sticky.pop_front();
            self.sticky_until = t + 5.;
        }
        if self.sticky.is_empty() {
            // An empty queue starts its window on the next frame, not from a
            // clock that kept running while nothing was happening.
            self.sticky_until = -1e9;
        }
        if self.sticky.len() < STICKY_QUEUE {
            self.sticky.push_back(event);
        } else {
            // The log must not lose an event silently: the counter is the only
            // way an audit can tell the shown windows from the real count.
            self.events_dropped = self.events_dropped.saturating_add(1);
        }
    }
    /// The event that has the log right now. Its five seconds start when it
    /// takes over, not when it was queued, so a burst still gets every window
    /// out to the qlog.
    fn sticky_event(&mut self, t: f64) -> Option<EventLog> {
        if self.sticky.is_empty() {
            return None;
        }
        if t >= self.sticky_until {
            if self.sticky_until > -1e8 {
                self.sticky.pop_front();
            }
            self.sticky_until = t + 5.;
            if self.sticky.is_empty() {
                return None;
            }
        }
        self.sticky
            .front()
            .filter(|event| event.window_ms > 0)
            .copied()
    }
    fn kf_gain(&self, index: usize) -> f64 {
        let gain = self.kf.get(index).map(|band| band.g).unwrap_or(f64::NAN);
        if gain.is_finite() && gain > 0. {
            gain
        } else {
            // No estimate yet: the K9 vehicle model's own gain is ~2.3. It only
            // shapes the logged cap until the IV has evidence.
            2.3
        }
    }
    fn tick(&mut self, t: f64, sample: &Sample, speed: f64) {
        self.i_high = sample.i.abs() > 0.35;
        self.authority_short = sample.safety_limited || sample.saturated;
        // A held frame (manual table, fault, stale model, freeze) does not
        // decide anything either: the gate has to hold the whole learner, not
        // only the samples it would collect.
        if self.paused {
            return;
        }
        let estimates = [
            self.iv[0].estimate(),
            self.iv[1].estimate(),
            self.iv[2].estimate(),
        ];
        for (entry, estimate) in self.kf.iter_mut().zip(estimates) {
            entry.update(estimate, sample.factor, 1.);
        }
        self.kp_cap = kp_critical(sample.delay, KP_TAU_S, self.kf_gain(2))
            .map(|value| (KP_CEIL_COEF * value).min(KP_MAX))
            .unwrap_or(KP_MAX);
        // Kf evidence lives per speed band (band L is below 30 km/h); only the
        // Kp/Ki/Kd judgement needs the faster road.
        if speed < EVAL_MIN_SPEED {
            return;
        }
        if let Some(report) = self.metrics.window() {
            if report.hunt > 1.0 {
                let cut = (0.05 * report.hunt.min(2.0)).min(0.05);
                let step = cut.min(self.kp * 0.10);
                self.kp = (self.kp - step).clamp(KP_MIN, KP_MAX);
                self.kp_no_up_until = t + 60.;
                self.kp_up_streak = 0;
                // Hunting: more derivative damping to stop the oscillation.
                self.kd_add(KD_STEP_UP * report.hunt.min(2.0));
            } else if report.under > 0.10
                && report.hunt < 0.5
                && t >= self.kp_no_up_until
                && self.kp < KP_MAX
            {
                self.kp_up_streak = self.kp_up_streak.saturating_add(1);
                if self.kp_up_streak >= 3 {
                    self.kp = (self.kp + KP_STEP_UP).clamp(KP_MIN, KP_MAX);
                    self.kp_up_streak = 0;
                }
                // Clean but short: derivative damping is not needed, back it off.
                self.kd_sub(KD_STEP_DOWN);
            } else {
                self.kp_up_streak = 0;
            }
        }
        if let Some((beta, intercept)) = self.metrics.regression() {
            self.bias = intercept;
            self.kf_conflict = beta.abs() > 0.08;
            // Ki is the intercept (steady bias), not the slope: a proportional
            // shortfall the Kf side is supposed to explain must not raise it.
            let ready = self.metrics.bias_hits(12, 0.04, beta) >= 8
                && self.metrics.last_report.hunt < 0.5
                && self.metrics.carry_over().abs() < 0.03
                && sample.i.abs() < 0.35
                && !self.kf_conflict
                && t >= self.ki_up_until;
            if ready {
                self.ki = (self.ki + 0.01).clamp(KI_MIN, KI_MAX);
                self.ki_up_until = t + 120.;
            }
        }
        if self.metrics.carry_over() > 0.08 && t >= self.ki_down_until {
            self.ki = (self.ki * 0.95).clamp(KI_MIN, KI_MAX);
            self.ki_down_until = t + 60.;
        }
        self.clamp_ki();
        self.kp_target = self.kp;
        self.ki_target = self.ki;
        self.kd_target = self.kd;
    }
    /// `Ki` stays inside the setting range (the old `Ki <= 0.35 * Kp` coupling
    /// was another ceiling below the web range and is gone, 2026-12-24).
    fn clamp_ki(&mut self) {
        self.ki = self.ki.clamp(KI_MIN, KI_MAX);
    }
    /// Add to `Kd` inside its 10-minute budget.
    fn kd_add(&mut self, amount: f64) {
        if !amount.is_finite() || amount <= 0. {
            return;
        }
        let next = (self.kd + amount).clamp(KD_MIN, KD_MAX);
        let spent = next - self.kd;
        if spent <= 0. || self.kd_up_credit + spent > KD_UP_BUDGET {
            return;
        }
        self.kd_up_credit += spent;
        self.kd = next;
    }
    /// Subtract from `Kd` inside its 10-minute budget.
    fn kd_sub(&mut self, amount: f64) {
        if !amount.is_finite() || amount <= 0. {
            return;
        }
        let next = (self.kd - amount).clamp(KD_MIN, KD_MAX);
        let spent = self.kd - next;
        if spent <= 0. || self.kd_down_credit + spent > KD_DOWN_BUDGET {
            return;
        }
        self.kd_down_credit += spent;
        self.kd = next;
    }
    fn episode(&mut self, t: f64, speed: f64, episode: &driver::Episode) {
        self.episodes = self.episodes.saturating_add(1);
        let hunt = self.metrics.last_report.hunt;
        let decision = driver::classify(episode, hunt);
        let index = band(speed);
        // The counters describe the drive whether or not this frame may teach;
        // only the gain changes are held.
        match decision.class {
            driver::Class::Excluded => {}
            driver::Class::Uncertain => self.uncertain = self.uncertain.saturating_add(1),
            driver::Class::Assist => self.class_a = self.class_a.saturating_add(1),
            driver::Class::Saturated => {
                self.class_c = self.class_c.saturating_add(1);
                self.authority_short = true;
            }
            driver::Class::Counter | driver::Class::Hunt => {
                self.class_b = self.class_b.saturating_add(1);
            }
        }
        if self.paused {
            return;
        }
        match decision.class {
            driver::Class::Assist => {
                self.bump_up(0.010 * decision.weight, index);
                // Pulling towards the path: responsiveness matters more than damping.
                self.kd_sub(0.005 * decision.weight);
            }
            driver::Class::Counter => {
                self.bump_down(0.025 * decision.weight * decision.phi[0], index, 0);
                self.bump_down(0.040 * decision.weight * decision.phi[1], index, 1);
                self.bump_down(0.010 * decision.weight * decision.phi[2], index, 2);
                // Counter-steering against the path: a little more damping.
                self.kd_add(0.010 * decision.weight);
            }
            driver::Class::Hunt => {
                self.bump_down(0.040 * decision.weight, index, 0);
                self.kd_add(0.020 * decision.weight);
                self.kp_no_up_until = t + 300.;
            }
            _ => {}
        }
    }
    fn bump_up(&mut self, amount: f64, index: usize) {
        if !amount.is_finite() || amount <= 0. {
            return;
        }
        // The full web setting range is the ceiling (2026-12-24: the old
        // 0.75 * Kp_crit cap was below the default 1.0 and stopped Kp learning
        // upward; `kp_cap` is still logged as a stability diagnostic). The
        // budget is spent by the log change that is actually made: Kp and the
        // band's Kf move together.
        let kp = (self.kp * amount.exp()).min(KP_MAX).max(self.kp);
        let (kf_before, kf) = match self.kf.get(index) {
            Some(entry) => (entry.kf, bump(entry.kf, amount, KF_MIN, KF_MAX)),
            None => (f64::NAN, f64::NAN),
        };
        let mut spent = (kp / self.kp).ln().abs();
        if kf_before.is_finite() && kf.is_finite() && kf_before > 0. {
            spent += (kf / kf_before).ln().abs();
        }
        if spent <= 0. || self.up_credit + spent > UP_BUDGET {
            return;
        }
        self.up_credit += spent;
        self.kp = kp;
        if let Some(entry) = self.kf.get_mut(index) {
            entry.kf = kf;
        }
        self.clamp_ki();
    }
    fn bump_down(&mut self, amount: f64, index: usize, gain: usize) {
        if !amount.is_finite() || self.down_credit + amount > DOWN_BUDGET {
            return;
        }
        self.down_credit += amount;
        match gain {
            0 => {
                self.kp = bump(self.kp, -amount, KP_MIN, KP_MAX);
                self.clamp_ki();
            }
            1 => self.ki = bump(self.ki, -amount, KI_MIN, KI_MAX),
            _ => {
                if let Some(entry) = self.kf.get_mut(index) {
                    entry.kf = bump(entry.kf, -amount, KF_MIN, KF_MAX);
                }
            }
        }
    }
    fn snapshot(
        &self,
        sample: &Sample,
        index: usize,
        a_yaw: f64,
        a_des: f64,
        yaw_sign: f64,
    ) -> LearnLog {
        let kf = kf_at(sample.speed, self.kf[0].kf, self.kf[1].kf, self.kf[2].kf);
        let estimate = self.kf.get(index).copied().unwrap_or(self.kf[2]);
        let reports = [
            self.iv[0].diagnostics(),
            self.iv[1].diagnostics(),
            self.iv[2].diagnostics(),
        ];
        let sat = |i: usize| {
            let frames = self.band_frames.get(i).copied().unwrap_or(0);
            if frames == 0 {
                f32::NAN
            } else {
                self.band_saturated.get(i).copied().unwrap_or(0) as f32 / frames as f32
            }
        };
        LearnLog {
            mode: self.mode,
            epoch: self.epoch,
            hold: self.hold,
            kp: self.kp as f32,
            ki: self.ki as f32,
            kf: kf as f32,
            kd: self.kd as f32,
            kp_target: self.kp_target as f32,
            ki_target: self.ki_target as f32,
            kd_target: self.kd_target as f32,
            kf_l: self.kf[0].kf as f32,
            kf_m: self.kf[1].kf as f32,
            kf_h: self.kf[2].kf as f32,
            g_l: self.kf[0].g as f32,
            g_m: self.kf[1].g as f32,
            g_h: self.kf[2].g as f32,
            n_l: self.kf[0].n_eff as f32,
            n_m: self.kf[1].n_eff as f32,
            n_h: self.kf[2].n_eff as f32,
            confidence: estimate.confidence as f32,
            factor: sample.factor as f32,
            hunt: self.metrics.last_report.hunt as f32,
            under: self.metrics.last_report.under as f32,
            kp_cap: if self.kp_cap.is_finite() {
                self.kp_cap as f32
            } else {
                f32::NAN
            },
            bias: self.bias as f32,
            carry: self.metrics.carry_over() as f32,
            ki_cap: KI_MAX as f32,
            kf_conflict: self.kf_conflict,
            kf_at_bound: self.kf.iter().any(|band| band.at_bound),
            i_high: self.i_high,
            authority_short: self.authority_short,
            sat_l: sat(0),
            sat_m: sat(1),
            sat_h: sat(2),
            class_a: self.class_a,
            class_b: self.class_b,
            class_c: self.class_c,
            stage: 1,
            mask: 1,
            cache_accepted: false,
            cache_reject: 0,
            dropped: self.dropped,
            events_dropped: self.events_dropped,
            run_id: self.run_id,
            a_yaw: a_yaw as f32,
            a_des: a_des as f32,
            yaw_sign: yaw_sign as f32,
            yaw_agree: self.yaw_agree as f32,
            error: sample.error as f32,
            error_lp: self.metrics.slow_error() as f32,
            u_req: sample.u_req as f32,
            u_can: sample.u_can as f32,
            p: sample.p as f32,
            i: sample.i as f32,
            f: sample.f as f32,
            can_raw: sample.can_raw as f32,
            episodes: self.episodes,
            uncertain: self.uncertain,
            plateaus: self.metrics.plateau_points() as u32,
            windows: self.metrics.windows,
            yaw_rate: sample.yaw_rate as f32,
            alpha: 1.,
            iv_committed: [
                reports[0].committed_s as f32,
                reports[1].committed_s as f32,
                reports[2].committed_s as f32,
            ],
            iv_pending: [
                reports[0].pending_blocks,
                reports[1].pending_blocks,
                reports[2].pending_blocks,
            ],
            iv_demand: [
                reports[0].demand_rejected,
                reports[1].demand_rejected,
                reports[2].demand_rejected,
            ],
            iv_nonfinite: [
                reports[0].nonfinite_rejected,
                reports[1].nonfinite_rejected,
                reports[2].nonfinite_rejected,
            ],
            iv_reject: [reports[0].reject, reports[1].reject, reports[2].reject],
            yaw_switches: self.yaw_switches,
        }
    }
}

fn current_mask(sample: &Sample) -> u32 {
    let mut mask = 0;
    if sample.fault_temporary {
        mask |= trigger::FAULT_TEMPORARY;
    }
    if sample.fault_permanent {
        mask |= trigger::FAULT_PERMANENT;
    }
    if !sample.can_valid {
        mask |= trigger::CAN_INVALID;
    }
    if sample.can_timeout {
        mask |= trigger::CAN_TIMEOUT;
    }
    if sample.sensors_invalid {
        mask |= trigger::SENSORS_INVALID;
    }
    if sample.invalid_lkas {
        mask |= trigger::INVALID_LKAS;
    }
    if sample.low_speed_alert {
        mask |= trigger::LOW_SPEED_ALERT;
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    /// A params store that answers nothing: the learner must then run in its
    /// default (shadow) mode.
    struct EmptyParams;
    impl Parameters for EmptyParams {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(0)
        }
        fn integer_or(&mut self, _: &'static str, default: i32) -> Result<i32, Error> {
            Ok(default)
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
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }

    fn sample(speed: f64, yaw: f64, curvature: f64, error: f64) -> Sample {
        Sample {
            speed,
            yaw_rate: yaw,
            curvature,
            error,
            actual_accel: -speed * yaw,
            factor: 2.3,
            gain_p: 1.0,
            gain_i: 0.1,
            gain_f: 1.0,
            delay: 0.2,
            active: true,
            model_checks: true,
            can_valid: true,
            ..Sample::default()
        }
    }

    #[test]
    fn kp_critical_matches_the_design_table() {
        // d = 0.20 s, tau = 0.25 s, G = 2.5 -> 1.06 (spec §4.2)
        let critical = kp_critical(0.20, 0.25, 2.5).expect("a limit");
        assert!((critical - 1.06).abs() < 0.03, "Kp_crit = {}", critical);
        // Longer delay lowers it, a stronger plant lowers it further.
        assert!(kp_critical(0.30, 0.25, 2.5).unwrap() < critical);
        assert!(kp_critical(0.20, 0.25, 5.0).unwrap() < critical);
        assert!(kp_critical(0., 0.25, 2.5).is_none());
    }

    #[test]
    fn band_edges_follow_the_spec() {
        assert_eq!(band(2.778), 0);
        assert_eq!(band(8.32), 0);
        assert_eq!(band(8.33), 1);
        assert_eq!(band(14.99), 1);
        assert_eq!(band(15.), 2);
        assert_eq!(band(30.), 2);
    }

    #[test]
    fn the_learner_runs_in_shadow_by_default_and_writes_a_log() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        let log = pif
            .update(&sample(20., 0.02, 0.05, 0.1), &mut params)
            .learn
            .expect("shadow mode logs");
        assert_eq!(log.mode, MODE_SHADOW);
        assert_eq!(log.stage, 1);
        assert!(log.kp.is_finite());
        assert_eq!(log.kp, 1.0);
    }

    #[test]
    fn the_sign_hypothesis_holds_inside_the_hysteresis_band() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        // A sample whose angle-model acceleration is too small to vote leaves
        // `yawAgree` where it is, so each step below is exactly one decision.
        let quiet = || {
            let mut input = sample(20., 0.02, 0.05, 0.1);
            input.actual_accel = 0.;
            input
        };
        assert_eq!(pif.yaw_sign, 1.);
        // Below the flip threshold: -1.
        pif.yaw_agree = YAW_FLIP - 0.005;
        let log = pif.update(&quiet(), &mut params).learn.unwrap();
        assert_eq!(log.yaw_sign, -1.);
        assert_eq!(pif.yaw_switches, 1);
        // Just inside the band: the running hypothesis holds instead of
        // flipping back on the frame after it went below the threshold.
        pif.yaw_agree = YAW_FLIP + 0.001;
        let log = pif.update(&quiet(), &mut params).learn.unwrap();
        assert_eq!(log.yaw_sign, -1.);
        assert_eq!(pif.yaw_switches, 1);
        // Above the far edge: it comes back, and the count says so.
        pif.yaw_agree = YAW_BACK + 0.05;
        let log = pif.update(&quiet(), &mut params).learn.unwrap();
        assert_eq!(log.yaw_sign, 1.);
        assert_eq!(pif.yaw_switches, 2);
        assert_eq!(log.yaw_switches, 2);
    }

    #[test]
    fn the_iv_diagnostics_reach_the_log() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        // Steady 72 km/h: band H is the only one that can collect samples, and
        // its demand (|z|) is below Z_MIN, so nothing is committed.
        let mut log = None;
        for _ in 0..200 {
            log = pif
                .update(&sample(20., 0.001, 0.0005, 0.1), &mut params)
                .learn;
        }
        let log = log.expect("shadow mode logs");
        assert!(
            log.iv_demand[2] > 0,
            "band H demand rejections = {}",
            log.iv_demand[2]
        );
        assert_ne!(log.iv_reject[2] & estimate::reject::ROWS, 0);
        assert_eq!(log.iv_committed[2], 0.);
    }

    #[test]
    fn a_custom_table_holds_learning_and_says_why() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        let mut input = sample(20., 0.02, 0.05, 0.1);
        input.custom = 1;
        let log = pif.update(&input, &mut params).learn.unwrap();
        assert_ne!(log.hold & hold::CUSTOM, 0);
        assert_eq!(log.kf_h, 1.0);
    }

    #[test]
    fn a_fault_keeps_the_pre_fault_window_in_the_event() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for i in 0..400 {
            let mut input = sample(20., 0.02, 0.05, 0.1);
            input.steer_torque = 10. + (i % 7) as f64;
            input.u_req = 0.3;
            pif.update(&input, &mut params);
        }
        let mut faulted = sample(20., 0.02, 0.05, 0.1);
        faulted.fault_temporary = true;
        let log = pif.update(&faulted, &mut params);
        let event = log.event.expect("an event");
        assert_ne!(event.triggers & trigger::FAULT_TEMPORARY, 0);
        assert_eq!(event.window_ms, 3000);
        assert_eq!(event.u_req_max, 0.3);
        assert!(event.stress.is_finite());
        // Sticky for five seconds.
        let mut after = sample(20., 0.02, 0.05, 0.1);
        after.fault_temporary = true;
        for _ in 0..400 {
            assert!(pif.update(&after, &mut params).event.is_some());
        }
        for _ in 0..200 {
            after.fault_temporary = false;
            pif.update(&after, &mut params);
        }
        assert!(pif.sticky_event(1000.).is_none());
    }

    #[test]
    fn a_grip_does_not_disturb_the_gains_it_is_there_to_measure() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for _ in 0..200 {
            pif.update(&sample(20., 0.02, 0.05, 0.1), &mut params);
        }
        let before = pif.kp;
        let mut pressed = sample(20., 0.02, 0.05, 0.1);
        pressed.pressed = true;
        pressed.steer_torque = 120.;
        for _ in 0..100 {
            let log = pif.update(&pressed, &mut params).learn.unwrap();
            assert_ne!(log.hold & hold::PRESSED, 0);
        }
        assert_eq!(pif.kp, before);
    }

    #[test]
    fn consecutive_events_are_published_one_after_another() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for _ in 0..400 {
            pif.update(&sample(20., 0.02, 0.05, 0.1), &mut params);
        }
        let mut fault = sample(20., 0.02, 0.05, 0.1);
        fault.fault_temporary = true;
        let first = pif.update(&fault, &mut params).event.expect("first");
        let mut both = fault;
        both.can_timeout = true;
        let mut seen = vec![first.id];
        for _ in 0..1200 {
            if let Some(event) = pif.update(&both, &mut params).event {
                if !seen.contains(&event.id) {
                    seen.push(event.id);
                }
            }
        }
        assert_eq!(seen.len(), 2, "both windows must reach the log: {seen:?}");
        // A quiet stretch empties the queue; the next event still goes out.
        let mut quiet = sample(20., 0.02, 0.05, 0.1);
        for _ in 0..1200 {
            pif.update(&quiet, &mut params);
        }
        quiet.low_speed_alert = true;
        let later = pif
            .update(&quiet, &mut params)
            .event
            .expect("a later event");
        assert!(later.id > first.id);
    }

    #[test]
    fn the_frame_that_starts_a_freeze_says_so_in_the_log() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for _ in 0..400 {
            pif.update(&sample(20., 0.02, 0.05, 0.1), &mut params);
        }
        let mut faulted = sample(20., 0.02, 0.05, 0.1);
        faulted.fault_temporary = true;
        let log = pif.update(&faulted, &mut params).learn.expect("shadow");
        assert_ne!(log.hold & hold::FAULT, 0);
        assert_ne!(log.hold & hold::FROZEN, 0);
    }

    #[test]
    fn a_held_frame_moves_no_gain() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for _ in 0..4_000 {
            pif.update(&sample(20., 0.02, 0.05, 0.1), &mut params);
        }
        let held = (
            pif.kp,
            pif.ki,
            pif.kf[0].kf,
            pif.kf[1].kf,
            pif.kf[2].kf,
            pif.kp_target,
            pif.ki_target,
        );
        let mut manual = sample(20., 0.02, 0.05, 0.1);
        manual.custom = 1;
        manual.pressed = true;
        manual.steer_torque = 150.;
        for _ in 0..6_000 {
            pif.update(&manual, &mut params);
        }
        assert_eq!(
            held,
            (
                pif.kp,
                pif.ki,
                pif.kf[0].kf,
                pif.kf[1].kf,
                pif.kf[2].kf,
                pif.kp_target,
                pif.ki_target,
            )
        );
    }

    #[test]
    fn the_mode_key_is_registered_and_unset_reads_as_shadow() {
        // A key that is not in `openpilot/common/params_keys.h` is
        // `Error::UnknownKey` from `params` (`path()`), not an empty value, and
        // the leaner used to propagate that error into the control frame. The
        // key must exist in the registry, and an unset key must read as the
        // shadow default.
        assert!(openpilot_params::metadata("LateralPifMode").is_some());
        let root = std::env::temp_dir().join(format!("pif-params-{}", std::process::id()));
        let mut params = openpilot_params::Params::open(&root, "d").expect("a params dir");
        assert_eq!(
            params.integer_or("LateralPifMode", MODE_SHADOW).unwrap(),
            MODE_SHADOW
        );
        // What an unregistered key does, for the record.
        assert!(params.integer_or("PifModeNotInTheRegistry", 1).is_err());
        // And the learner itself never returns that error: it runs in shadow.
        let log = Pif::default()
            .update(&sample(20., 0.02, 0.05, 0.1), &mut params)
            .learn
            .expect("shadow mode logs");
        assert_eq!(log.mode, MODE_SHADOW);
    }

    #[test]
    fn hostile_inputs_do_not_panic_or_produce_a_gain_outside_the_range() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        let mut seed = 99u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for i in 0..5_000 {
            let mut input = sample(
                random() * 60.,
                random() * 2. - 1.,
                random() * 0.4 - 0.2,
                random() * 4. - 2.,
            );
            if i % 97 == 0 {
                input.yaw_rate = f64::NAN;
            }
            if i % 131 == 0 {
                input.speed = f64::INFINITY;
            }
            if i % 53 == 0 {
                input.saturated = true;
            }
            if i % 211 == 0 {
                input.fault_temporary = true;
            }
            let log = pif.update(&input, &mut params).learn.unwrap();
            assert!((KP_MIN..=KP_MAX).contains(&pif.kp), "kp = {}", pif.kp);
            assert!((KI_MIN..=KI_MAX).contains(&pif.ki), "ki = {}", pif.ki);
            assert!((KD_MIN..=KD_MAX).contains(&pif.kd), "kd = {}", pif.kd);
            assert!((KF_MIN..=KF_MAX).contains(&pif.kf[0].kf));
            assert!(log.kp.is_finite());
        }
    }

    struct SwitchParams {
        apply: bool,
    }
    impl Parameters for SwitchParams {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(1)
        }
        fn integer_or(&mut self, _: &'static str, default: i32) -> Result<i32, Error> {
            Ok(default)
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn boolean(&mut self, _: &'static str) -> Result<bool, Error> {
            Ok(self.apply)
        }
        fn string(&mut self, _: &'static str) -> Result<Option<String>, Error> {
            Ok(if self.apply {
                Some("1".to_string())
            } else {
                None
            })
        }
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }

    /// A synthetic plant `a = g * u` driven by an exogenous 0.1 Hz demand `z`:
    /// enough valid IV evidence after 60 s, clean metrics after 10 s windows.
    fn plant_sample(i: usize) -> Sample {
        let t = i as f64 * DT;
        let speed = 20.;
        let g = 2.3;
        let z = 0.9 * (2. * std::f64::consts::PI * 0.1 * t).sin();
        let u_internal = z / g * 0.8;
        let mut input = sample(speed, (g * u_internal) / speed, z / (speed * speed), 0.005);
        input.actual_accel = g * u_internal;
        input.u_req = -u_internal;
        input.p = input.error;
        input
    }

    #[test]
    fn learning_ranges_cover_the_whole_web_setting_range() {
        // carrot_settings.json: LateralTorqueKpV/KiV/Kf 0..200 x 0.01, Kd 0..10000 x 0.01.
        assert_eq!((KP_MIN, KP_MAX), (0.0, 2.0));
        assert_eq!((KI_MIN, KI_MAX), (0.0, 2.0));
        assert_eq!((KF_MIN, KF_MAX), (0.0, 2.0));
        assert_eq!((KD_MIN, KD_MAX), (0.0, 100.0));
    }

    #[test]
    fn the_apply_switch_promotes_to_apply_mode_and_waits_for_evidence() {
        let mut pif = Pif::default();
        let mut params = SwitchParams { apply: true };
        let log = pif
            .update(&sample(20., 0.02, 0.05, 0.1), &mut params)
            .learn
            .expect("apply mode logs");
        assert_eq!(log.mode, MODE_APPLY);
        assert!(pif.apply_enabled());
        assert!(pif.apply_target().is_none(), "no evidence yet");

        for i in 0..12_000 {
            pif.update(&plant_sample(i), &mut params);
        }
        assert!(
            pif.metrics.windows >= APPLY_MIN_WINDOWS,
            "windows = {}",
            pif.metrics.windows
        );
        assert!(
            pif.clean_s >= APPLY_MIN_CLEAN_S,
            "clean_s = {}",
            pif.clean_s
        );
        let target = pif.apply_target().expect("enough evidence");
        assert!((target[0] - pif.kp).abs() < 1e-12);
        assert!((target[1] - pif.ki).abs() < 1e-12);
        assert!(
            target[2].is_finite() && (0.5..1.5).contains(&target[2]),
            "kf = {}",
            target[2]
        );
        assert!((target[3] - pif.kd).abs() < 1e-12);

        // A gated frame (manual steering) holds the application.
        let mut pressed = plant_sample(12_000);
        pressed.pressed = true;
        pif.update(&pressed, &mut params);
        assert!(pif.apply_target().is_none());
        // Low speed / standstill too.
        let mut slow = plant_sample(12_001);
        slow.speed = 2.0;
        pif.update(&slow, &mut params);
        assert!(pif.apply_target().is_none());
    }

    #[test]
    fn the_apply_switch_defaults_to_shadow_and_the_key_is_registered() {
        assert!(openpilot_params::metadata("LateralPifApply").is_some());
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        let log = pif
            .update(&sample(20., 0.02, 0.05, 0.1), &mut params)
            .learn
            .unwrap();
        assert_eq!(log.mode, MODE_SHADOW);
        assert!(!pif.apply_enabled());
        assert!(pif.apply_target().is_none());
        let mut switched = SwitchParams { apply: true };
        let mut log = None;
        for _ in 0..10 {
            log = pif
                .update(&sample(20., 0.02, 0.05, 0.1), &mut switched)
                .learn;
        }
        assert_eq!(log.expect("apply mode logs").mode, MODE_APPLY);
    }

    #[test]
    fn hunting_raises_kd_and_a_clean_shortfall_lowers_it() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        // 1 Hz oscillation at speed: hunt > 1 every 10 s window.
        for i in 0..3_500 {
            let t = i as f64 * DT;
            let error = 0.35 * (2. * std::f64::consts::PI * 1.0 * t).sin();
            let mut input = sample(20., 0., 0.0025, error);
            input.actual_accel = 0.;
            input.p = error;
            pif.update(&input, &mut params);
        }
        assert!(pif.kd > 0.0, "kd = {}", pif.kd);
        let high = pif.kd;
        // Steady shortfall with no hunting: derivative damping backs off.
        for _ in 0..10_000 {
            let mut input = sample(20., 0., 0.0025, 0.3);
            input.actual_accel = 0.;
            input.p = 0.3;
            pif.update(&input, &mut params);
        }
        assert!(pif.kd < high, "kd = {} (was {})", pif.kd, high);
    }

    #[test]
    fn kp_can_learn_above_the_old_stability_cap() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        // Clean, steady under-track at 72 km/h: U = 0.30 -> Kp up after 3 windows.
        for _ in 0..4_500 {
            let mut input = sample(20., 0., 0.0025, 0.3);
            input.actual_accel = 0.;
            input.p = 0.3;
            pif.update(&input, &mut params);
        }
        assert!(pif.kp > 1.0, "kp = {}", pif.kp);
        assert!(pif.kp <= KP_MAX);
    }

    #[test]
    fn reset_learning_drops_learned_gains_back_to_the_start() {
        let mut pif = Pif::default();
        let mut params = EmptyParams;
        for _ in 0..4_500 {
            let mut input = sample(20., 0., 0.0025, 0.3);
            input.actual_accel = 0.;
            input.p = 0.3;
            pif.update(&input, &mut params);
        }
        assert!(pif.kp > 1.0, "kp = {}", pif.kp);
        let run_id = pif.run_id;
        pif.reset_learning();
        assert_eq!(pif.run_id, run_id);
        assert_eq!((pif.kp, pif.ki, pif.kd), (1., 0.1, 0.));
        assert!(!pif.initialized);
        assert_eq!(pif.frame, 0);
    }
}
