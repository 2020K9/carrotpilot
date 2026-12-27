//! carrot-wip `openpilot/selfdrive/controls/lib/lead_margin.py` (upstream
//! 12-26 `7c927b5a0`, always on without the device flag from `db3f72c54`):
//! deceleration trim for sustained, same-lane radar following.
//!
//! Only biases an already-braking lead-MPC target (negative, under 1.8 m/s²)
//! further down by at most 0.45 m/s², after the same radar track has been
//! followed for 0.5 s with a persistent closing deficit. It never softens
//! existing braking, never raises the target, and its speed window
//! (4 < vEgo < 22 m/s) stays clear of the queue-follow range, so rolling gap
//! relief and this trim never overlap. The lead selection, MPC trajectory,
//! stop state and FCW are untouched: only the target acceleration moves,
//! inside the current acceleration limits.

use crate::car_state::CarState;
use crate::lead::Lead;

const MIN_EGO: f64 = 4.;
const MAX_EGO: f64 = 22.;
const MIN_DREL: f64 = 3.;
const MAX_DREL: f64 = 55.;
const MIN_DESIRED: f64 = 4.;
const MAX_DESIRED: f64 = 65.;
const MAX_ABS_YREL: f64 = 1.2;
const MAX_TRACK_GAP_S: f64 = 0.15;
const START_AGE_S: f64 = 0.5;
const MAX_TRIM: f64 = 0.45;
const DEFICIT_GAIN: f64 = 0.105;
const CLOSING_GAIN: f64 = 0.75;
const TRIM_UP_RATE: f64 = 0.35;
const TRIM_DOWN_RATE: f64 = 0.55;
const FLOOR: f64 = -1.8;

/// `LeadMargin.apply`'s eligible frame: the car is engaged with long control
/// active, CAN valid, moving, with no blinker or pedal, and the car/radar
/// messages are fresh (`carrot::Input.mode_checks`). The gear and the Parallax
/// actuator flag of upstream's check are not carried by this planner's input
/// (K9 is in Drive while engaged; Parallax steering is not wired into
/// longitudinal here).
pub fn eligible(car: &CarState, enabled: bool, long_active: bool, fresh: bool) -> bool {
    enabled
        && long_active
        && fresh
        && car.can_valid
        && !car.standstill
        && !(car.left_blinker || car.right_blinker || car.gas_pressed || car.brake_pressed)
}

#[derive(Clone, Debug, Default)]
pub struct LeadMargin {
    track: Option<i32>,
    last: Option<f64>,
    age: f64,
    trim: f64,
}

impl LeadMargin {
    pub fn clear(&mut self) {
        self.track = None;
        self.last = None;
        self.age = 0.;
        self.trim = 0.;
    }

    /// The trim itself: `target`, or lower by up to 0.45 m/s² while the same
    /// radar lead is followed with a closing deficit. `enabled` is the frame's
    /// full admission; any failed condition clears the state at once.
    pub fn step(
        &mut self,
        now: f64,
        target: f64,
        enabled: bool,
        lead: &Lead,
        ego: f64,
        desired: f64,
    ) -> f64 {
        let values = [
            now, target, ego, desired, lead.d_rel, lead.v_rel, lead.y_rel,
        ];
        if !(enabled
            && lead.status
            && lead.radar
            && lead.radar_track_id >= 0
            && values.iter().all(|value| value.is_finite())
            && ego > MIN_EGO
            && ego < MAX_EGO
            && lead.d_rel > MIN_DREL
            && lead.d_rel < MAX_DREL
            && desired > MIN_DESIRED
            && desired < MAX_DESIRED
            && lead.y_rel.abs() < MAX_ABS_YREL)
        {
            self.clear();
            return target;
        }
        let Some(last) = self.last else {
            self.clear();
            self.last = Some(now);
            self.track = Some(lead.radar_track_id);
            return target;
        };
        let dt = now - last;
        if self.track != Some(lead.radar_track_id) || !(dt > 0. && dt <= MAX_TRACK_GAP_S) {
            self.clear();
            self.last = Some(now);
            self.track = Some(lead.radar_track_id);
            return target;
        }
        self.last = Some(now);
        self.age += dt;
        // Correct only a persistent closing deficit. Never soften existing braking.
        let deficit = (desired - lead.d_rel - 0.25).max(0.);
        let closing = (-lead.v_rel - 0.20).max(0.);
        let mut request = 0.;
        if self.age >= START_AGE_S && target < 0. {
            let scale = ((target + 1.8) / 0.8).clamp(0., 1.);
            request = MAX_TRIM
                .min(DEFICIT_GAIN * deficit)
                .min(CLOSING_GAIN * closing)
                * scale;
        }
        self.trim =
            (self.trim - TRIM_DOWN_RATE * dt).max(request.min(self.trim + TRIM_UP_RATE * dt));
        if target >= 0. {
            self.trim = 0.;
            return target;
        }
        target.min(FLOOR.max(target - self.trim))
    }

    /// The lead-MPC target after the trim, kept inside `[minimum, target]`.
    /// `enabled` is the planner's admission (lead MPC source, no reset, no
    /// force decel, no lane change or rolling relief, preview on, Scheme A);
    /// a stale frame or non-finite limit clears the state and returns `target`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply(
        &mut self,
        now: f64,
        target: f64,
        desired: f64,
        enabled: bool,
        lead: &Lead,
        ego: f64,
        minimum: f64,
    ) -> f64 {
        if !enabled || !minimum.is_finite() || !target.is_finite() {
            self.clear();
            return target;
        }
        let proposed = self.step(now, target, enabled, lead, ego, desired);
        target.min(minimum.max(proposed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue_follow::{Input as QueueInput, QueueFollow};

    fn lead() -> Lead {
        Lead {
            status: true,
            radar: true,
            radar_track_id: 44,
            d_rel: 8.,
            v_rel: -1.,
            y_rel: 0.2,
            ..Lead::default()
        }
    }

    struct Case {
        margin: LeadMargin,
        lead: Lead,
        now: f64,
    }

    impl Case {
        fn new() -> Self {
            Self {
                margin: LeadMargin::default(),
                lead: lead(),
                now: 0.,
            }
        }

        /// The upstream fixture frame: 9 m/s, desired distance 14 m, target
        /// -0.3 m/s², minimum -2 m/s².
        fn run(&mut self, dt: f64, target: f64, minimum: f64, enabled: bool, desired: f64) -> f64 {
            self.now += dt;
            self.margin
                .apply(self.now, target, desired, enabled, &self.lead, 9., minimum)
        }
    }

    /// The upstream `active` fixture: 41 frames at 50 ms; the first ten frames
    /// stay at the target and the last frame sits at -0.3 - 0.45 = -0.75.
    fn active() -> Case {
        let mut case = Case::new();
        let mut outputs = Vec::new();
        for _ in 0..41 {
            outputs.push(case.run(0.05, -0.3, -2., true, 14.));
        }
        assert!(
            outputs[..10].iter().all(|v| *v == -0.3),
            "{:?}",
            &outputs[..10]
        );
        assert!((outputs[40] - (-0.75)).abs() < 1e-9, "{}", outputs[40]);
        let max_step = outputs
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0., f64::max);
        assert!(max_step <= 0.35 * 0.05 + 1e-8, "{max_step}");
        case
    }

    #[test]
    fn a_sustained_same_lane_lead_trims_the_braking_target_to_the_cap() {
        let _ = active();
    }

    #[test]
    fn a_fresh_track_or_a_long_gap_restarts_the_trim() {
        let mut case = active();
        case.lead.radar_track_id += 1;
        for _ in 0..10 {
            assert_eq!(case.run(0.05, -0.3, -2., true, 14.), -0.3);
        }
        let mut case = active();
        // A frame gap longer than 0.15 s restarts the observation.
        assert_eq!(case.run(0.25, -0.3, -2., true, 14.), -0.3);
    }

    #[test]
    fn tracking_failures_clear_the_trim() {
        for change in 0..7 {
            let mut case = active();
            match change {
                0 => case.lead.radar_track_id = 45,
                1 => case.lead.radar_track_id = -1,
                2 => case.lead.status = false,
                3 => case.lead.radar = false,
                4 => case.lead.y_rel = 1.3,
                5 => case.lead.v_rel = f64::NAN,
                _ => case.lead.d_rel = f64::INFINITY,
            }
            assert_eq!(case.run(0.05, -0.3, -2., true, 14.), -0.3, "{change}");
        }
    }

    #[test]
    fn speed_outside_the_margin_window_is_left_alone() {
        let mut case = active();
        // 4 m/s and 22 m/s are strict limits.
        for ego in [3., 4., 22., 23.] {
            let mut margin = LeadMargin::default();
            let mut out = 0.;
            for i in 0..41 {
                let now = 1. + i as f64 * 0.05;
                out = margin.apply(now, -0.3, 14., true, &lead(), ego, -2.);
            }
            assert_eq!(out, -0.3, "{ego}");
        }
        assert_eq!(case.run(0.05, -0.3, -2., true, 14.), -0.75);
    }

    #[test]
    fn an_unmodified_target_is_never_softened_or_raised() {
        let mut case = active();
        assert_eq!(case.run(0.05, -0.3, -0.35, true, 14.), -0.35);
        assert!(case.run(0.05, -1.7, -2., true, 14.) >= -1.8);
        assert_eq!(case.run(0.05, -3.1, -2., true, 14.), -3.1);
        assert_eq!(case.run(0.05, 0.25, -2., true, 14.), 0.25);
        assert_eq!(case.run(0.25, -0.3, -2., true, 14.), -0.3);
        assert_eq!(case.run(0.05, -0.3, -2., false, 14.), -0.3);
        assert_eq!(case.run(0.05, -0.3, -2., true, f64::NAN), -0.3);
        // Non-finite limits clear and return the target.
        let mut margin = LeadMargin::default();
        assert_eq!(
            margin.apply(1., -0.3, 14., true, &lead(), 9., f64::NAN),
            -0.3
        );
    }

    #[test]
    fn no_deficit_or_no_closing_means_no_trim() {
        let mut open = Case::new();
        open.lead.d_rel = 15.;
        for _ in 0..40 {
            assert_eq!(open.run(0.05, -0.3, -2., true, 14.), -0.3);
        }
        let mut pulling_away = Case::new();
        pulling_away.lead.d_rel = 8.;
        pulling_away.lead.v_rel = 1.;
        for _ in 0..40 {
            assert_eq!(pulling_away.run(0.05, -0.3, -2., true, 14.), -0.3);
        }
    }

    #[test]
    fn eligibility_needs_can_engaged_long_active_fresh_and_no_pedal_or_blinker() {
        let car = CarState {
            v_ego: 9.,
            can_valid: true,
            ..CarState::default()
        };
        assert!(eligible(&car, true, true, true));
        for change in 0..7 {
            let mut c = car.clone();
            let (enabled, long, fresh) = match change {
                0 => {
                    c.brake_pressed = true;
                    (true, true, true)
                }
                1 => {
                    c.gas_pressed = true;
                    (true, true, true)
                }
                2 => {
                    c.can_valid = false;
                    (true, true, true)
                }
                3 => {
                    c.left_blinker = true;
                    (true, true, true)
                }
                4 => {
                    c.right_blinker = true;
                    (true, true, true)
                }
                5 => {
                    c.standstill = true;
                    (true, true, true)
                }
                _ => (false, false, true),
            };
            assert!(!eligible(&c, enabled, long, fresh), "{change}");
        }
        assert!(!eligible(&car, true, true, false));
    }

    #[test]
    fn the_margin_and_queue_speed_ranges_do_not_overlap() {
        for speed in [0., 1., 2.29, 2.3, 3., 4., 4.01, 10., 21.99, 22.] {
            let car = CarState {
                v_ego: speed,
                can_valid: true,
                ..CarState::default()
            };
            let lead = Lead {
                status: true,
                radar: true,
                radar_track_id: 12,
                a_lead_k: 0.,
                v_rel: -0.4,
                v_lead: 1.,
                d_rel: 8.,
                y_rel: 0.,
                ..Lead::default()
            };
            let mut queue = QueueFollow::default();
            let mut margin = LeadMargin::default();
            let mut target = 0.;
            for i in 0..80 {
                let t = 1. + i as f64 * 0.05;
                let relief = queue.update(&QueueInput {
                    car: &car,
                    lead: &lead,
                    now: t,
                    stop_distance: 6.,
                    enabled: true,
                    stopping: false,
                });
                target = margin.step(t, -0.5, true, &lead, speed, 12.);
                assert!(!(relief > 0. && target < -0.5), "speed {speed}");
            }
            assert_eq!(target < -0.5, speed > 4. && speed < 22., "speed {speed}");
        }
    }
}
